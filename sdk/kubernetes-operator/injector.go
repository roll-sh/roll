package main

// The injector (`operator inject`, docs/secrets.md "A Kubernetes injector"): a mutating admission
// webhook that adds roll secrets' local agent to a pod that asks for it, as a native sidecar, as
// Vault Agent Injector and Infisical's agent injector do. It holds no roll credential and never
// calls roll: the sidecar logs in as the pod's own service account (a projected token for roll's
// audience) through the identity the pod names, so what it adds is exactly what the pod's author
// could have written by hand (docs/secrets/platforms.md, "A sidecar"), and an identity's subject
// rule still decides who may use it.

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net/http"
	"regexp"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
	"unicode/utf8"
)

const (
	// injectLabel opts a pod in (the webhook's objectSelector): only "true" injects.
	injectLabel = "secrets.roll.sh/inject"
	// annotationPrefix is every annotation the injector reads.
	annotationPrefix = "secrets.roll.sh/"
	// injectedAnnotation marks a pod the injector changed: a second admission leaves it alone.
	injectedAnnotation = annotationPrefix + "injected"

	agentName      = "roll-secrets-agent"
	oidcVolume     = "roll-secrets-oidc"
	agentVolume    = "roll-secrets-agent"
	templateVolume = "roll-secrets-template"
	agentDir       = "/run/roll"
	oidcDir        = "/var/run/secrets/roll"
	templateDir    = "/run/roll-template"
	agentTokenFile = agentDir + "/agent-token"
	defaultPort    = 2773
	// maxInlineTemplate caps each inline template (a pod's annotations together are 256 KiB).
	maxInlineTemplate = 16 << 10
	// maxFiles caps the files a pod has the agent write, its templates' and write's together (the
	// agent writes 32 at most, and refuses to start with more).
	maxFiles = 32
	// maxCerts caps cert.NAME annotations (the agent keeps 8 at most); each is certFiles files.
	maxCerts  = 8
	certFiles = 3
	// maxCertNames caps the names one certificate asks for (the agent's own cap).
	maxCertNames = 100
)

// The annotations a pod may set (each validated; any other under the prefix is refused).
var annotations = map[string]string{
	"identity":                "the workload identity the sidecar logs in as (idn_…; required)",
	"environment":             "the environment a read that names none reads, and what's prefetched (required)",
	"project":                 "the project (prj_…, or its name); the identity's own when left out",
	"path":                    "the folder a read that names none reads (default /)",
	"prefetch":                "folders read before the app starts, ENV:PATH,… (default the environment's path)",
	"write":                   "also write the folder to a file in the agent's memory volume: dotenv or json",
	"template":                "render the agent's file from this template ({{ .KEY | json }}…; 16 KiB at most)",
	"template-configmap":      "render the agent's file from a template in a ConfigMap of the pod's namespace: NAME/KEY",
	"template-output":         "the rendered file's name in /run/roll (default secrets)",
	"template.NAME":           "one more template, inline, rendered to /run/roll/NAME (16 KiB at most; 32 files a pod, write's included)",
	"template-configmap.NAME": "one more template, from a ConfigMap of the pod's namespace (NAME/KEY), rendered to /run/roll/NAME",
	"cert.NAME":               "a certificate from one of the project's CAs, CA:NAMES (the CA's name or ca_… id, then DNS names or IP addresses, comma-separated), its cert.pem, key.pem and chain.pem in /run/roll/NAME (3 files of the pod's 32)",
	"cert-lifetime":           "how long each cert.NAME certificate lives, 90m, 24h or 7d (5m to the CA's longest; default the CA's, 30 days): required with mode: init, where nothing renews it",
	"mode":                    "sidecar (the default: the agent runs beside the app and keeps its files up to date) or init (it writes the files once, before the app starts, and exits)",
	"file-group":              "the group (a GID) the agent's files are shared through (0640), when its containers run as different users; else the pod's fsGroup, only with a containers list",
	"containers":              "the containers given the agent (comma-separated; default all)",
	"run-as-user":             "the user the sidecar runs as, when the pod's securityContext names none (the app's image's user)",
	"port":                    "the agent's port on 127.0.0.1 (default 2773)",
	"image":                   "the agent's image (default the injector's)",
	"cpu-request":             "the sidecar's CPU request",
	"cpu-limit":               "the sidecar's CPU limit",
	"memory-request":          "the sidecar's memory request",
	"memory-limit":            "the sidecar's memory limit",
}

// injectorConfig is the injector's own: what every sidecar gets.
type injectorConfig struct {
	// apiURL is roll's API, given to the sidecar (ROLL_API_URL).
	apiURL string
	// audience is the projected token's audience (default the API's URL, as the operator's and the
	// CSI provider's).
	audience string
	// image is the agent's image (an image whose entrypoint is roll, with roll on its PATH).
	image string
	// resources are the sidecar's defaults, by annotation name (cpu-request…).
	resources map[string]string
}

// The pod as far as the injector reads it. Patches are computed against it; nothing is written
// back from it, so fields it doesn't know stay as they were.
type podSpecView struct {
	Metadata struct {
		Name         string            `json:"name"`
		GenerateName string            `json:"generateName"`
		Labels       map[string]string `json:"labels"`
		Annotations  map[string]string `json:"annotations"`
	} `json:"metadata"`
	Spec struct {
		ServiceAccountName string           `json:"serviceAccountName"`
		SecurityContext    *securityContext `json:"securityContext"`
		Volumes            []struct {
			Name string `json:"name"`
		} `json:"volumes"`
		InitContainers []containerView `json:"initContainers"`
		Containers     []containerView `json:"containers"`
	} `json:"spec"`
}

type securityContext struct {
	RunAsUser  *int64 `json:"runAsUser"`
	RunAsGroup *int64 `json:"runAsGroup"`
	// Pod-level only.
	FSGroup            *int64  `json:"fsGroup"`
	SupplementalGroups []int64 `json:"supplementalGroups"`
}

type containerView struct {
	Name            string           `json:"name"`
	SecurityContext *securityContext `json:"securityContext"`
	Env             []struct {
		Name string `json:"name"`
	} `json:"env"`
	VolumeMounts []struct {
		Name      string `json:"name"`
		MountPath string `json:"mountPath"`
	} `json:"volumeMounts"`
	// Set only on our own sidecar (restartPolicy: Always): another init container that sets it is
	// someone else's sidecar, given the agent like any container.
	RestartPolicy string `json:"restartPolicy"`
}

// target is a container given the agent, with its JSON pointer.
type target struct {
	path string
	c    containerView
}

// patchOp is one RFC 6902 operation.
type patchOp struct {
	Op    string `json:"op"`
	Path  string `json:"path"`
	Value any    `json:"value,omitempty"`
}

// refusal is why a pod that asked can't be injected: a denied admission, its message naming the
// annotation or field.
type refusal struct{ msg string }

func (r *refusal) Error() string { return r.msg }

func refuse(format string, a ...any) error { return &refusal{fmt.Sprintf(format, a...)} }

var (
	identityRe = regexp.MustCompile(`^idn_[A-Za-z0-9]{1,64}$`)
	pathRe     = regexp.MustCompile(`^/$|^(/[A-Za-z0-9_-]+)+/?$`)
	// A Kubernetes quantity (resource.Quantity's grammar, as far as a person writes one).
	quantityRe  = regexp.MustCompile(`^[0-9]+(\.[0-9]+)?(m|k|M|G|T|P|E|Ki|Mi|Gi|Ti|Pi|Ei|e[0-9]+)?$`)
	imageRe     = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._/:@-]{0,254}$`)
	containerRe = regexp.MustCompile(`^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$`)
	// A ConfigMap's name (a DNS subdomain) and one of its keys.
	configMapRe = regexp.MustCompile(`^[a-z0-9]([-a-z0-9.]{0,251}[a-z0-9])?/[-._A-Za-z0-9]{1,253}$`)
	fileNameRe  = regexp.MustCompile(`^[A-Za-z0-9_][A-Za-z0-9._-]{0,63}$`)
	// A CA's name or ca_… id, and a certificate's name (a DNS name, a wildcard, or an IP address).
	caRe       = regexp.MustCompile(`^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$`)
	certNameRe = regexp.MustCompile(`^[A-Za-z0-9*.:_-]{1,253}$`)
	lifetimeRe = regexp.MustCompile(`^[1-9][0-9]{0,6}[mhd]$`)
)

// want is what a pod asked for, validated.
type want struct {
	identity, environment, project, path string
	prefetch                             []string
	write                                string // "", dotenv or json
	// A template, inline or from a ConfigMap (NAME/KEY), and the file it renders to.
	template, templateConfigMap, templateOutput string
	// More templates (template.NAME, template-configmap.NAME), each rendered to /run/roll/NAME.
	named []namedTemplate
	// Certificates (cert.NAME), each in /run/roll/NAME.
	certs        []namedCert
	certLifetime string // cert-lifetime, as given
	init         bool   // mode: init
	fileGroup    *int64
	containers   []string
	runAsUser    *int64
	port         int
	image        string
	resources    map[string]string
}

// namedTemplate is a template.NAME or template-configmap.NAME annotation: its file's name in
// /run/roll, and the template inline or as a ConfigMap's NAME/KEY.
type namedTemplate struct {
	name, inline, configMap string
}

// namedCert is a cert.NAME annotation: its directory's name in /run/roll, and its CA:NAMES.
type namedCert struct {
	name, spec string
}

// templateSource is one template the sidecar reads: where it is in the template volume, and
// where it comes from (an annotation, or a ConfigMap's key).
type templateSource struct {
	path, annotation, configMap string
}

// asked reads the pod's annotations strictly: a bad or unknown one is a refusal naming it.
func asked(ann map[string]string, cfg injectorConfig) (*want, error) {
	w := &want{port: defaultPort, image: cfg.image, path: "/", resources: map[string]string{}}
	for k, v := range cfg.resources {
		w.resources[k] = v
	}
	var keys []string
	for k := range ann {
		if strings.HasPrefix(k, annotationPrefix) {
			keys = append(keys, k)
		}
	}
	sort.Strings(keys)
	for _, k := range keys {
		name, v := strings.TrimPrefix(k, annotationPrefix), ann[k]
		if k == injectedAnnotation {
			continue
		}
		bad := func(why string) error { return refuse("%s: %s (got %q)", k, why, v) }
		if kind, file, ok := strings.Cut(name, "."); ok && (kind == "template" || kind == "template-configmap") {
			if !fileNameRe.MatchString(file) || file == "agent-token" {
				return nil, refuse("%s: a template's file name in /run/roll after the dot: A-Z, a-z, 0-9, ., _ and -, not agent-token", k)
			}
			t := namedTemplate{name: file}
			if kind == "template" {
				if v == "" || len(v) > maxInlineTemplate || !utf8.ValidString(v) {
					return nil, refuse("%s: a template, 1 byte to %d KiB of UTF-8 (got %d bytes): a longer one goes in a ConfigMap (%stemplate-configmap.%s)", k, maxInlineTemplate>>10, len(v), annotationPrefix, file)
				}
				t.inline = v
			} else {
				if !configMapRe.MatchString(v) {
					return nil, bad("a ConfigMap in the pod's namespace and its key, NAME/KEY")
				}
				t.configMap = v
			}
			w.named = append(w.named, t)
			continue
		}
		if dir, ok := strings.CutPrefix(name, "cert."); ok {
			if !fileNameRe.MatchString(dir) || dir == "agent-token" {
				return nil, refuse("%s: a certificate's directory name in /run/roll after the dot: A-Z, a-z, 0-9, ., _ and -, not agent-token", k)
			}
			ca, names, ok := strings.Cut(v, ":")
			list := strings.Split(names, ",")
			valid := ok && caRe.MatchString(ca) && len(list) <= maxCertNames
			for _, n := range list {
				valid = valid && certNameRe.MatchString(strings.TrimSpace(n))
			}
			if !valid {
				return nil, bad(fmt.Sprintf("CA:NAMES, the CA's name (or ca_… id) and the certificate's DNS names or IP addresses, comma-separated (%d at most)", maxCertNames))
			}
			w.certs = append(w.certs, namedCert{name: dir, spec: v})
			continue
		}
		if _, ok := annotations[name]; !ok || strings.Contains(name, ".") {
			return nil, refuse("%s isn't an annotation the roll secrets injector knows (it reads %s)", k, known())
		}
		switch name {
		case "identity":
			if !identityRe.MatchString(v) {
				return nil, bad("a workload identity's id, idn_…")
			}
			w.identity = v
		case "environment":
			if !envName(v) {
				return nil, bad("an environment's name: 1–48 characters, no control characters, commas or colons, not starting with -")
			}
			w.environment = v
		case "project":
			if v == "" || len(v) > 128 || strings.TrimSpace(v) != v || strings.HasPrefix(v, "-") || strings.ContainsFunc(v, isControl) {
				return nil, bad("a project's prj_… id or its name")
			}
			w.project = v
		case "path":
			if !pathRe.MatchString(v) {
				return nil, bad("a folder: / or /folder/… of A-Z, a-z, 0-9, _ and -")
			}
			w.path = v
		case "prefetch":
			for _, f := range strings.Split(v, ",") {
				f = strings.TrimSpace(f)
				env, path, ok := strings.Cut(f, ":")
				if !ok || !envName(env) || !pathRe.MatchString(path) {
					return nil, bad("folders as ENV:PATH,… (production:/,production:/api)")
				}
				w.prefetch = append(w.prefetch, env+":"+path)
			}
		case "write":
			if v != "dotenv" && v != "json" {
				return nil, bad("dotenv or json")
			}
			w.write = v
		case "template":
			if v == "" || len(v) > maxInlineTemplate || !utf8.ValidString(v) {
				return nil, refuse("%s: a template, 1 byte to %d KiB of UTF-8 (got %d bytes): a longer one goes in a ConfigMap (%stemplate-configmap)", k, maxInlineTemplate>>10, len(v), annotationPrefix)
			}
			w.template = v
		case "template-configmap":
			if !configMapRe.MatchString(v) {
				return nil, bad("a ConfigMap in the pod's namespace and its key, NAME/KEY")
			}
			w.templateConfigMap = v
		case "template-output":
			if !fileNameRe.MatchString(v) || v == "agent-token" {
				return nil, bad("a file name in /run/roll: A-Z, a-z, 0-9, ., _ and -, not agent-token")
			}
			w.templateOutput = v
		case "file-group":
			n, err := strconv.ParseInt(v, 10, 64)
			if err != nil || n < 1 || n > 2147483647 {
				return nil, bad("a numeric group id, not 0 (root's)")
			}
			w.fileGroup = &n
		case "containers":
			for _, c := range strings.Split(v, ",") {
				c = strings.TrimSpace(c)
				if !containerRe.MatchString(c) {
					return nil, bad("container names, comma-separated")
				}
				w.containers = append(w.containers, c)
			}
		case "run-as-user":
			n, err := strconv.ParseInt(v, 10, 64)
			if err != nil || n < 0 || n > 2147483647 {
				return nil, bad("a numeric user id")
			}
			w.runAsUser = &n
		case "port":
			n, err := strconv.Atoi(v)
			if err != nil || n < 1 || n > 65535 {
				return nil, bad("a port, 1–65535")
			}
			w.port = n
		case "cert-lifetime":
			if !lifetimeRe.MatchString(v) {
				return nil, bad("a duration in minutes, hours or days: 90m, 24h, 7d")
			}
			w.certLifetime = v
		case "mode":
			if v != "sidecar" && v != "init" {
				return nil, bad("sidecar or init")
			}
			w.init = v == "init"
		case "image":
			if !imageRe.MatchString(v) {
				return nil, bad("an image reference")
			}
			w.image = v
		default: // the resources
			if !quantityRe.MatchString(v) {
				return nil, bad("a Kubernetes quantity (100m, 64Mi)")
			}
			w.resources[name] = v
		}
	}
	if w.identity == "" {
		return nil, refuse("%sidentity is required: the workload identity (idn_…) whose subject is the pod's service account", annotationPrefix)
	}
	if w.environment == "" {
		return nil, refuse("%senvironment is required: the environment the app reads", annotationPrefix)
	}
	if w.template != "" && w.templateConfigMap != "" {
		return nil, refuse("%stemplate and %stemplate-configmap are two templates: keep one", annotationPrefix, annotationPrefix)
	}
	if (w.template != "" || w.templateConfigMap != "") && w.write != "" {
		return nil, refuse("%swrite and a template both say what the agent's file holds: keep one", annotationPrefix)
	}
	if w.templateOutput != "" && w.template == "" && w.templateConfigMap == "" {
		return nil, refuse("%stemplate-output names a template's file, but the pod names no template (%stemplate or %stemplate-configmap)", annotationPrefix, annotationPrefix, annotationPrefix)
	}
	if (w.template != "" || w.templateConfigMap != "") && w.templateOutput == "" {
		w.templateOutput = "secrets"
	}
	// Every file in /run/roll is one template's (or write's): named once.
	seen := map[string]bool{}
	if out := w.outFile(); out != "" {
		seen[strings.TrimPrefix(out, agentDir+"/")] = true
	}
	for _, t := range w.named {
		if seen[t.name] {
			return nil, refuse("/run/roll/%s is named twice (by %stemplate.%s or %stemplate-configmap.%s, and another of them, %stemplate-output or %swrite): name each file once", t.name, annotationPrefix, t.name, annotationPrefix, t.name, annotationPrefix, annotationPrefix)
		}
		seen[t.name] = true
	}
	for _, c := range w.certs {
		if seen[c.name] {
			return nil, refuse("/run/roll/%s is named twice (by %scert.%s, and a template, %stemplate-output or %swrite): name each file once", c.name, annotationPrefix, c.name, annotationPrefix, annotationPrefix)
		}
		seen[c.name] = true
	}
	if w.certLifetime != "" && len(w.certs) == 0 {
		return nil, refuse("%scert-lifetime is how long each certificate lives, but the pod names none (%scert.NAME)", annotationPrefix, annotationPrefix)
	}
	if len(w.certs) > maxCerts {
		return nil, refuse("the pod names %d certificates (%scert.NAME): %d at most", len(w.certs), annotationPrefix, maxCerts)
	}
	// seen holds every file: write's or the pod's template's, each named template's, and each
	// certificate's directory (3 files).
	if n := len(seen) + (certFiles-1)*len(w.certs); n > maxFiles {
		return nil, refuse("the pod names %d files for the agent to write (its templates', %swrite's and 3 for each certificate): %d at most", n, annotationPrefix, maxFiles)
	}
	if w.init {
		// Nothing listens: no port, nothing to prefetch, and only files to read.
		for _, a := range []string{"port", "prefetch"} {
			if _, ok := ann[annotationPrefix+a]; ok {
				return nil, refuse("%s%s: with %smode: init the agent writes its files and exits, and nothing listens: leave it out", annotationPrefix, a, annotationPrefix)
			}
		}
		// Written once and never renewed: with the CA's default lifetime (30 days) a pod that runs
		// longer serves an ended certificate, so how long it lasts is the pod's to say.
		if len(w.certs) > 0 && w.certLifetime == "" {
			return nil, refuse("%scert.NAME with %smode: init is written once, before the app starts, and never renewed, so a pod that outlives it serves an ended certificate: say how long it lives with %scert-lifetime (as long as the pod runs, within the CA's longest), or leave out %smode: init and the sidecar renews it", annotationPrefix, annotationPrefix, annotationPrefix, annotationPrefix)
		}
		if len(seen) == 0 {
			return nil, refuse("%smode: init writes files before the app starts and exits: name them with %swrite, a template (%stemplate, %stemplate.NAME…) or a certificate (%scert.NAME)", annotationPrefix, annotationPrefix, annotationPrefix, annotationPrefix, annotationPrefix)
		}
		return w, nil
	}
	if w.prefetch == nil {
		w.prefetch = []string{w.environment + ":" + w.path}
	}
	return w, nil
}

// outFile is where the agent writes the folder (ROLL_SECRETS_FILE), or "" when it writes none.
func (w *want) outFile() string {
	switch {
	case w.templateOutput != "":
		return agentDir + "/" + w.templateOutput
	case w.write == "json":
		return agentDir + "/secrets.json"
	case w.write != "":
		return agentDir + "/secrets.env"
	}
	return ""
}

// templateSources are the templates the sidecar reads, in the order it's given them: the pod's
// template (at template), then each named one (at named/NAME).
func (w *want) templateSources() []templateSource {
	var out []templateSource
	switch {
	case w.template != "":
		out = append(out, templateSource{path: "template", annotation: annotationPrefix + "template"})
	case w.templateConfigMap != "":
		out = append(out, templateSource{path: "template", configMap: w.templateConfigMap})
	}
	for _, t := range w.named {
		src := templateSource{path: "named/" + t.name, configMap: t.configMap}
		if t.inline != "" {
			src.annotation = annotationPrefix + "template." + t.name
		}
		out = append(out, src)
	}
	return out
}

func known() string {
	var names []string
	for n := range annotations {
		names = append(names, annotationPrefix+n)
	}
	sort.Strings(names)
	return strings.Join(names, ", ")
}

func isControl(r rune) bool { return r < 0x20 || r == 0x7f }

// envName is roll secrets' environment name (names::env_name), minus what the agent's --prefetch
// list separates on and a leading - (the agent's command line would read it as a flag).
func envName(s string) bool {
	n := len([]rune(s))
	return n >= 1 && n <= 48 && strings.TrimSpace(s) == s && !strings.HasPrefix(s, "-") && !strings.ContainsFunc(s, isControl) && !strings.ContainsAny(s, ",:")
}

// escape is a JSON pointer token (RFC 6901).
func escape(s string) string { return strings.NewReplacer("~", "~0", "/", "~1").Replace(s) }

// mutate is the patch that injects the agent into pod, in namespace ns, or none: nil when the pod
// didn't ask (or was injected already), a refusal when it asked wrongly. sidecar says whether the
// agent goes in as a native sidecar (it needs Kubernetes 1.29), not an init container that exits.
func mutate(raw []byte, ns string, cfg injectorConfig) ([]patchOp, bool, error) {
	ops, w, err := mutateWant(raw, ns, cfg)
	return ops, w != nil && !w.init, err
}

func mutateWant(raw []byte, ns string, cfg injectorConfig) ([]patchOp, *want, error) {
	if ns == "kube-system" {
		return nil, nil, nil
	}
	var pod podSpecView
	if err := json.Unmarshal(raw, &pod); err != nil {
		return nil, nil, refuse("the pod doesn't decode: %v", err)
	}
	if pod.Metadata.Labels[injectLabel] != "true" {
		return nil, nil, nil
	}
	ours := func(name string) bool { return name == agentName }
	hasAgent := false
	for _, c := range pod.Spec.InitContainers {
		hasAgent = hasAgent || ours(c.Name)
	}
	for _, c := range pod.Spec.Containers {
		hasAgent = hasAgent || ours(c.Name)
	}
	if _, marked := pod.Metadata.Annotations[injectedAnnotation]; marked {
		if hasAgent {
			return nil, nil, nil // injected already: a reinvocation, or a pod copied from an injected one
		}
		return nil, nil, refuse("%s is the injector's own mark, but the pod has no %s container: remove the annotation", injectedAnnotation, agentName)
	}
	if hasAgent {
		return nil, nil, refuse("the pod already has a container named %s: rename it, or drop the %s label and keep your own sidecar", agentName, injectLabel)
	}
	injectorVolume := func(name string) bool { return name == oidcVolume || name == agentVolume || name == templateVolume }
	for _, v := range pod.Spec.Volumes {
		if injectorVolume(v.Name) {
			return nil, nil, refuse("the pod already has a volume named %s, which the injector adds", v.Name)
		}
	}
	// The injector's volumes reach only the containers it serves (and the sidecar): a container that
	// already names one would mount it once the volume exists, served or not.
	for _, c := range slices.Concat(pod.Spec.InitContainers, pod.Spec.Containers) {
		for _, m := range c.VolumeMounts {
			if injectorVolume(m.Name) {
				return nil, nil, refuse("container %s already mounts a volume named %s, which the injector adds for the containers it serves (%scontainers): remove the mount", c.Name, m.Name, annotationPrefix)
			}
		}
	}
	w, err := asked(pod.Metadata.Annotations, cfg)
	if err != nil {
		return nil, nil, err
	}

	// The containers given the agent: every one (init containers too, which start after it), or
	// the ones the annotation names, each of which must exist.
	var targets []target
	for i, c := range pod.Spec.InitContainers {
		targets = append(targets, target{fmt.Sprintf("/spec/initContainers/%d", i), c})
	}
	for i, c := range pod.Spec.Containers {
		targets = append(targets, target{fmt.Sprintf("/spec/containers/%d", i), c})
	}
	if w.containers != nil {
		var picked []target
		for _, name := range w.containers {
			found := false
			for _, t := range targets {
				if t.c.Name == name {
					picked, found = append(picked, t), true
				}
			}
			if !found {
				return nil, nil, refuse("%scontainers names %s, which the pod doesn't have", annotationPrefix, name)
			}
		}
		targets = picked
	}

	user, group, err := sharing(pod.Spec.SecurityContext, w, targets)
	if err != nil {
		return nil, nil, err
	}
	var podUser *int64
	if pod.Spec.SecurityContext != nil {
		podUser = pod.Spec.SecurityContext.RunAsUser
	}

	var ops []patchOp
	// First the existing containers, by their indexes before the sidecar goes in front.
	mount := map[string]any{"name": agentVolume, "mountPath": agentDir, "readOnly": true}
	// In init mode nothing listens and there's no token: the containers get the files only.
	var env []map[string]any
	if !w.init {
		env = append(env,
			map[string]any{"name": "ROLL_AGENT_TOKEN_FILE", "value": agentTokenFile},
			map[string]any{"name": "ROLL_AGENT_URL", "value": fmt.Sprintf("http://127.0.0.1:%d", w.port)},
		)
	}
	if out := w.outFile(); out != "" {
		env = append(env, map[string]any{"name": "ROLL_SECRETS_FILE", "value": out})
	}
	for _, t := range targets {
		for _, m := range t.c.VolumeMounts {
			if m.MountPath == agentDir || strings.HasPrefix(m.MountPath, agentDir+"/") {
				return nil, nil, refuse("container %s already mounts %s, where the injector puts the agent's token", t.c.Name, m.MountPath)
			}
		}
		for _, e := range t.c.Env {
			for _, ours := range env {
				if e.Name == ours["name"] {
					return nil, nil, refuse("container %s already sets %s, which the injector sets", t.c.Name, e.Name)
				}
			}
		}
		if t.c.VolumeMounts == nil {
			ops = append(ops, patchOp{"add", t.path + "/volumeMounts", []any{mount}})
		} else {
			ops = append(ops, patchOp{"add", t.path + "/volumeMounts/-", mount})
		}
		if len(env) == 0 {
			continue
		}
		if t.c.Env == nil {
			ops = append(ops, patchOp{"add", t.path + "/env", env})
		} else {
			for _, e := range env {
				ops = append(ops, patchOp{"add", t.path + "/env/-", e})
			}
		}
	}

	volumes := []any{
		map[string]any{"name": oidcVolume, "projected": map[string]any{"sources": []any{
			map[string]any{"serviceAccountToken": map[string]any{"audience": cfg.audience, "expirationSeconds": 3600, "path": "token"}},
		}}},
		map[string]any{"name": agentVolume, "emptyDir": map[string]any{"medium": "Memory"}},
	}
	// Templates reach the sidecar only, read-only, beside (never in) the memory volume: one projected
	// volume of the pod's own annotations (downward API) and its ConfigMaps' keys.
	if v := templateVolumeFor(w.templateSources()); v != nil {
		volumes = append(volumes, v)
	}
	if pod.Spec.Volumes == nil {
		ops = append(ops, patchOp{"add", "/spec/volumes", volumes})
	} else {
		for _, v := range volumes {
			ops = append(ops, patchOp{"add", "/spec/volumes/-", v})
		}
	}

	sidecar := sidecarFor(w, cfg, user, podUser, group)
	if pod.Spec.InitContainers == nil {
		ops = append(ops, patchOp{"add", "/spec/initContainers", []any{sidecar}})
	} else {
		// First: the app's own init containers start after it (in init mode, after it wrote the
		// files and exited), and can read too.
		ops = append(ops, patchOp{"add", "/spec/initContainers/0", sidecar})
	}

	if pod.Metadata.Annotations == nil {
		ops = append(ops, patchOp{"add", "/metadata/annotations", map[string]string{injectedAnnotation: "true"}})
	} else {
		ops = append(ops, patchOp{"add", "/metadata/annotations/" + escape(injectedAnnotation), "true"})
	}
	return ops, w, nil
}

// templateVolumeFor is the projected volume holding the templates, or nil when there are none:
// the annotations' in one downward API source, then each ConfigMap's keys in a source of its own
// (in the order first named).
func templateVolumeFor(sources []templateSource) map[string]any {
	if len(sources) == 0 {
		return nil
	}
	var inline []any
	var maps []string
	keys := map[string][]any{}
	for _, s := range sources {
		if s.annotation != "" {
			inline = append(inline, map[string]any{"path": s.path, "fieldRef": map[string]any{"fieldPath": "metadata.annotations['" + s.annotation + "']"}})
			continue
		}
		name, key, _ := strings.Cut(s.configMap, "/")
		if _, ok := keys[name]; !ok {
			maps = append(maps, name)
		}
		keys[name] = append(keys[name], map[string]any{"key": key, "path": s.path})
	}
	var projected []any
	if inline != nil {
		projected = append(projected, map[string]any{"downwardAPI": map[string]any{"items": inline}})
	}
	for _, name := range maps {
		projected = append(projected, map[string]any{"configMap": map[string]any{"name": name, "items": keys[name]}})
	}
	return map[string]any{"name": templateVolume, "projected": map[string]any{"sources": projected}}
}

// sharedGroup is the group the agent's files are shared through, and whether the injector must
// give it to the sidecar itself (its runAsGroup) because the pod doesn't give it to every container.
type sharedGroup struct {
	gid       int64
	setOnSelf bool
}

// sharing decides who the agent runs as, and how the containers it serves read its files. Its
// token file (and its --write file) is 0600, so one user serves containers of one user. Containers
// of different users read through a group instead, as Vault Agent Injector's do: the files are
// 0640 with the group secrets.roll.sh/file-group names, else the pod's fsGroup when
// secrets.roll.sh/containers lists the containers served, and every one of them that doesn't run as
// the agent's user must have it (the pod's fsGroup or supplementalGroups, or its own runAsGroup).
// Sharing is always the pod's explicit ask: an fsGroup alone is every container's, a sidecar's of
// someone else too (a log shipper), so with the default containers (all) it shares nothing and a
// pod of two users is denied. One user never widens to a group unless the annotation asks.
func sharing(podSC *securityContext, w *want, targets []target) (*int64, *sharedGroup, error) {
	var podUser, podGroup, fsGroup *int64
	var supplemental []int64
	if podSC != nil {
		podUser, podGroup, fsGroup, supplemental = podSC.RunAsUser, podSC.RunAsGroup, podSC.FSGroup, podSC.SupplementalGroups
	}
	uid := func(c containerView) *int64 {
		if c.SecurityContext != nil && c.SecurityContext.RunAsUser != nil {
			return c.SecurityContext.RunAsUser
		}
		return podUser
	}
	// Every container's user, and the first two that differ.
	var first *int64
	firstFrom, other, otherFrom := "", (*int64)(nil), ""
	for _, t := range targets {
		u := uid(t.c)
		if u == nil {
			continue
		}
		if first == nil {
			first, firstFrom = u, t.c.Name
		} else if *first != *u && other == nil {
			other, otherFrom = u, t.c.Name
		}
	}

	gid := w.fileGroup
	from := annotationPrefix + "file-group"
	if gid == nil && other != nil {
		switch {
		case fsGroup != nil && w.containers != nil:
			gid, from = fsGroup, "the pod's fsGroup"
		case fsGroup != nil:
			return nil, nil, refuse("containers %s and %s run as different users (%d, %d): the agent's token file is 0600 for one user, and the injector shares it through the pod's fsGroup (%d) only when the pod asks, because every container with the group could read the token and ask the agent for values. List the containers that read in %scontainers (they share the fsGroup then), or name the group in %sfile-group; or give the agent only containers of one user (%scontainers)", firstFrom, otherFrom, *first, *other, *fsGroup, annotationPrefix, annotationPrefix, annotationPrefix)
		default:
			return nil, nil, refuse("containers %s and %s run as different users (%d, %d), and the pod has no group to share the agent's files through: its token file is 0600 for one user. Set spec.securityContext.fsGroup and list the containers that read in %scontainers, or name a group every container that reads has (its runAsGroup, or one of the pod's supplementalGroups) in %sfile-group; or give the agent only containers of one user (%scontainers)", firstFrom, otherFrom, *first, *other, annotationPrefix, annotationPrefix, annotationPrefix)
		}
	}
	if gid == nil {
		user := first
		if w.runAsUser != nil {
			if user != nil && *user != *w.runAsUser {
				return nil, nil, refuse("%srun-as-user is %d, but container %s runs as %d: leave the annotation out", annotationPrefix, *w.runAsUser, firstFrom, *user)
			}
			user = w.runAsUser
		}
		if user == nil {
			return nil, nil, refuse("the pod names no user: the agent's token file is 0600, so the agent runs as the app's user. Set spec.securityContext.runAsUser (or the containers'), or the image's user in %srun-as-user", annotationPrefix)
		}
		return user, nil, nil
	}
	if *gid == 0 {
		return nil, nil, refuse("%s is 0, root's group: the agent's files would be shared with everything running as it. Name the group the app's containers share in %sfile-group", from, annotationPrefix)
	}

	// The agent's own user: the annotation's, the pod's, else the first container's.
	user := w.runAsUser
	if user == nil {
		user = podUser
	}
	if user == nil {
		user = first
	}
	if user == nil {
		return nil, nil, refuse("the pod names no user: the agent needs one of its own. Set spec.securityContext.runAsUser (or the containers'), or the agent's in %srun-as-user", annotationPrefix)
	}
	inPod := (fsGroup != nil && *fsGroup == *gid) || slices.Contains(supplemental, *gid)
	for _, t := range targets {
		if u := uid(t.c); u != nil && *u == *user {
			continue // the files' owner
		}
		g := podGroup
		if t.c.SecurityContext != nil && t.c.SecurityContext.RunAsGroup != nil {
			g = t.c.SecurityContext.RunAsGroup
		}
		if inPod || (g != nil && *g == *gid) {
			continue
		}
		runs := "as its image's user"
		if u := uid(t.c); u != nil {
			runs = fmt.Sprintf("as user %d", *u)
		}
		return nil, nil, refuse("container %s runs %s without group %d (%s), so it couldn't read the agent's files: give the pod fsGroup %d, or add %d to its supplementalGroups, or set the container's runAsGroup to it", t.c.Name, runs, *gid, from, *gid, *gid)
	}
	g := podGroup
	return user, &sharedGroup{gid: *gid, setOnSelf: !inPod && (g == nil || *g != *gid)}, nil
}

// sidecarFor is the agent's container: a native sidecar (restartPolicy: Always, Kubernetes 1.29+)
// whose startup probe passes once its prefetch (and its files) are done, so the app starts after;
// or, in init mode, a plain init container running `agent --once`, which the app starts after.
func sidecarFor(w *want, cfg injectorConfig, user, podUser *int64, group *sharedGroup) map[string]any {
	args := []string{"secrets"}
	if w.project != "" {
		args = append(args, "-p", w.project)
	}
	args = append(args, "-e", w.environment)
	if w.path != "/" {
		args = append(args, "--path", w.path)
	}
	port := strconv.Itoa(w.port)
	if w.init {
		args = append(args, "agent", "--once")
	} else {
		args = append(args, "agent", "--port", port, "--token-file", agentTokenFile, "--prefetch", strings.Join(w.prefetch, ","))
	}
	switch {
	case w.template != "" || w.templateConfigMap != "":
		args = append(args, "--write", w.outFile(), "--template", templateDir+"/template")
	case w.write != "":
		args = append(args, "--write", w.outFile(), "--write-format", w.write)
	}
	for _, t := range w.named {
		args = append(args, "--render", templateDir+"/named/"+t.name+"="+agentDir+"/"+t.name)
	}
	for _, c := range w.certs {
		args = append(args, "--cert", c.spec+"="+agentDir+"/"+c.name)
	}
	if w.certLifetime != "" {
		args = append(args, "--cert-lifetime", w.certLifetime)
	}
	if group != nil {
		args = append(args, "--file-group", strconv.FormatInt(group.gid, 10), "--file-mode", "0640")
	}
	sc := map[string]any{
		"allowPrivilegeEscalation": false,
		"readOnlyRootFilesystem":   true,
		"capabilities":             map[string]any{"drop": []string{"ALL"}},
		"seccompProfile":           map[string]any{"type": "RuntimeDefault"},
	}
	if podUser == nil || *podUser != *user {
		sc["runAsUser"] = *user
	}
	if *user != 0 {
		sc["runAsNonRoot"] = true
	}
	if group != nil && group.setOnSelf {
		sc["runAsGroup"] = group.gid
	}
	requests, limits := map[string]string{}, map[string]string{}
	for name, v := range w.resources {
		kind, which, _ := strings.Cut(name, "-")
		if which == "request" {
			requests[kind] = v
		} else {
			limits[kind] = v
		}
	}
	resources := map[string]any{}
	if len(requests) > 0 {
		resources["requests"] = requests
	}
	if len(limits) > 0 {
		resources["limits"] = limits
	}
	mounts := []map[string]any{
		{"name": oidcVolume, "mountPath": oidcDir, "readOnly": true},
		{"name": agentVolume, "mountPath": agentDir},
	}
	if len(w.templateSources()) > 0 {
		mounts = append(mounts, map[string]any{"name": templateVolume, "mountPath": templateDir, "readOnly": true})
	}
	c := map[string]any{
		"name":            agentName,
		"image":           w.image,
		"imagePullPolicy": "IfNotPresent",
		"args":            args,
		"env": []map[string]any{
			{"name": "ROLL_API_URL", "value": cfg.apiURL},
			{"name": "ROLL_IDENTITY", "value": w.identity},
			{"name": "ROLL_OIDC_TOKEN_FILE", "value": oidcDir + "/token"},
		},
		"volumeMounts":    mounts,
		"resources":       resources,
		"securityContext": sc,
	}
	// In init mode a plain init container: it writes the files and exits 0, or the pod doesn't start.
	if !w.init {
		c["restartPolicy"] = "Always"
		c["startupProbe"] = map[string]any{
			"exec":             map[string]any{"command": []string{"roll", "secrets", "agent", "--health", "--port", port}},
			"periodSeconds":    1,
			"timeoutSeconds":   5,
			"failureThreshold": 120,
		}
	}
	return c
}

// The AdmissionReview, as far as the injector reads and answers it (admission.k8s.io/v1).
type admissionReview struct {
	APIVersion string             `json:"apiVersion"`
	Kind       string             `json:"kind"`
	Request    *admissionRequest  `json:"request,omitempty"`
	Response   *admissionResponse `json:"response,omitempty"`
}

type admissionRequest struct {
	UID  string `json:"uid"`
	Kind struct {
		Group   string `json:"group"`
		Version string `json:"version"`
		Kind    string `json:"kind"`
	} `json:"kind"`
	Namespace string          `json:"namespace"`
	Operation string          `json:"operation"`
	Object    json.RawMessage `json:"object"`
}

type admissionResponse struct {
	UID       string  `json:"uid"`
	Allowed   bool    `json:"allowed"`
	PatchType *string `json:"patchType,omitempty"`
	Patch     []byte  `json:"patch,omitempty"`
	Result    *struct {
		Code    int    `json:"code"`
		Message string `json:"message"`
	} `json:"result,omitempty"`
}

// injector answers admissions. ready reports whether the cluster runs native sidecars (1.29+):
// an older one gets a clear refusal, never a pod whose sidecar the API server silently made a
// plain init container that never ends.
type injector struct {
	cfg   injectorConfig
	ready func(context.Context) error
}

func (in *injector) review(ctx context.Context, req *admissionRequest) *admissionResponse {
	res := &admissionResponse{UID: req.UID, Allowed: true}
	if req.Kind.Kind != "Pod" || req.Kind.Group != "" || req.Operation != "CREATE" {
		return res
	}
	ops, sidecar, err := mutate(req.Object, req.Namespace, in.cfg)
	if err == nil && len(ops) > 0 && sidecar && in.ready != nil {
		err = in.ready(ctx)
	}
	if err != nil {
		res.Allowed = false
		res.Result = &struct {
			Code    int    `json:"code"`
			Message string `json:"message"`
		}{http.StatusBadRequest, "roll secrets injector: " + err.Error()}
		return res
	}
	if len(ops) == 0 {
		return res
	}
	patch, _ := json.Marshal(ops)
	kind := "JSONPatch"
	res.PatchType, res.Patch = &kind, patch
	return res
}

func (in *injector) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	switch {
	case r.URL.Path == "/healthz":
		w.WriteHeader(http.StatusOK)
		return
	case r.URL.Path != "/mutate" || r.Method != http.MethodPost:
		http.NotFound(w, r)
		return
	}
	// A pod is at most what etcd takes (1.5 MiB by default); the API server's review wraps it.
	body, err := io.ReadAll(io.LimitReader(r.Body, 4<<20))
	if err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	var rev admissionReview
	if err := json.Unmarshal(body, &rev); err != nil || rev.Request == nil {
		http.Error(w, "an AdmissionReview with a request", http.StatusBadRequest)
		return
	}
	resp := in.review(r.Context(), rev.Request)
	if !resp.Allowed {
		log.Printf("denied pod %s in %s: %s", podName(rev.Request.Object), rev.Request.Namespace, resp.Result.Message)
	} else if resp.Patch != nil {
		log.Printf("injected the agent into pod %s in %s", podName(rev.Request.Object), rev.Request.Namespace)
	}
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(admissionReview{APIVersion: "admission.k8s.io/v1", Kind: "AdmissionReview", Response: resp})
}

func podName(raw []byte) string {
	var p podSpecView
	_ = json.Unmarshal(raw, &p)
	if p.Metadata.Name != "" {
		return p.Metadata.Name
	}
	return p.Metadata.GenerateName + "…"
}

// nativeSidecars checks the API server's version once it's new enough (1.29+, native sidecars on
// by default), and again on each injection while it isn't, so an upgraded control plane needs no
// restart. A version it can't read lets the injection through (logged).
func nativeSidecars(k *kube) func(context.Context) error {
	var mu sync.Mutex
	ok := false
	return func(ctx context.Context) error {
		mu.Lock()
		defer mu.Unlock()
		if ok {
			return nil
		}
		ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
		defer cancel()
		var v struct {
			Major, Minor, GitVersion string
		}
		if err := k.call(ctx, http.MethodGet, "/version", "", nil, &v); err != nil {
			log.Printf("reading the cluster's version: %v (injecting anyway: it needs 1.29+)", err)
			return nil
		}
		major, _ := strconv.Atoi(v.Major)
		minor, _ := strconv.Atoi(strings.TrimRightFunc(v.Minor, func(r rune) bool { return r < '0' || r > '9' }))
		if major > 1 || (major == 1 && minor >= 29) {
			ok = true
			return nil
		}
		return fmt.Errorf("this cluster runs Kubernetes %s, and the injector's sidecar needs 1.29 or later (a native sidecar: an init container with restartPolicy: Always). Write the sidecar by hand as an ordinary container instead (docs/secrets/platforms.md, \"A sidecar\"), and drop the %s label", v.GitVersion, injectLabel)
	}
}
