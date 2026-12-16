package main

import (
	"bytes"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

var testInjector = injectorConfig{
	apiURL:    "https://roll.example.test",
	audience:  "https://roll.example.test",
	image:     "ghcr.io/roll-sh/roll:0.0.0-fake",
	resources: map[string]string{"cpu-request": "10m", "memory-request": "32Mi", "memory-limit": "128Mi"},
}

// admit posts the fixture (or review) to the injector's handler and returns its answer.
func admit(t *testing.T, in *injector, review []byte) admissionResponse {
	t.Helper()
	rec := httptest.NewRecorder()
	in.ServeHTTP(rec, httptest.NewRequest(http.MethodPost, "/mutate", bytes.NewReader(review)))
	if rec.Code != 200 {
		t.Fatalf("status %d: %s", rec.Code, rec.Body)
	}
	var out admissionReview
	if err := json.Unmarshal(rec.Body.Bytes(), &out); err != nil || out.Response == nil {
		t.Fatalf("not an AdmissionReview answer: %v %s", err, rec.Body)
	}
	if out.APIVersion != "admission.k8s.io/v1" || out.Kind != "AdmissionReview" {
		t.Fatalf("answered as %s %s", out.APIVersion, out.Kind)
	}
	return *out.Response
}

func fixture(t *testing.T, name string) []byte {
	t.Helper()
	b, err := os.ReadFile("testdata/" + name)
	if err != nil {
		t.Fatal(err)
	}
	return b
}

// applyPatch applies RFC 6902 add and test operations, the only ones the injector sends.
func applyPatch(t *testing.T, doc any, ops []patchOp) any {
	t.Helper()
	for _, op := range ops {
		parts := strings.Split(strings.TrimPrefix(op.Path, "/"), "/")
		for i, p := range parts {
			parts[i] = strings.NewReplacer("~1", "/", "~0", "~").Replace(p)
		}
		// Round-trip the value so it's plain JSON (maps and slices of any).
		var v any
		b, _ := json.Marshal(op.Value)
		_ = json.Unmarshal(b, &v)
		parent := doc
		for _, p := range parts[:len(parts)-1] {
			switch c := parent.(type) {
			case map[string]any:
				parent = c[p]
			case []any:
				i, _ := strconv.Atoi(p)
				parent = c[i]
			}
		}
		last := parts[len(parts)-1]
		set := func(nv any) {
			// Write the changed slice back into its parent.
			grand := doc
			for _, p := range parts[:len(parts)-2] {
				switch c := grand.(type) {
				case map[string]any:
					grand = c[p]
				case []any:
					i, _ := strconv.Atoi(p)
					grand = c[i]
				}
			}
			key := parts[len(parts)-2]
			switch g := grand.(type) {
			case map[string]any:
				g[key] = nv
			case []any:
				i, _ := strconv.Atoi(key)
				g[i] = nv
			}
		}
		switch c := parent.(type) {
		case map[string]any:
			if op.Op == "test" {
				if fmt.Sprint(c[last]) != fmt.Sprint(v) {
					t.Fatalf("test %s failed", op.Path)
				}
				continue
			}
			if _, exists := c[last]; exists {
				t.Fatalf("add %s: replaces a member (the injector only adds)", op.Path)
			}
			c[last] = v
		case []any:
			if last == "-" {
				set(append(c, v))
			} else {
				i, err := strconv.Atoi(last)
				if err != nil || i > len(c) {
					t.Fatalf("add %s: no such index", op.Path)
				}
				set(append(c[:i], append([]any{v}, c[i:]...)...))
			}
		default:
			t.Fatalf("add %s: no parent", op.Path)
		}
	}
	return doc
}

// checkPod is what the API server would refuse in what the injector made: a volume mount without
// its volume, a name or mount path twice, an env name twice.
func checkPod(t *testing.T, pod map[string]any) {
	t.Helper()
	spec := pod["spec"].(map[string]any)
	volumes := map[string]bool{}
	for _, v := range spec["volumes"].([]any) {
		name := v.(map[string]any)["name"].(string)
		if volumes[name] {
			t.Fatalf("volume %s twice", name)
		}
		volumes[name] = true
	}
	names := map[string]bool{}
	for _, list := range []string{"initContainers", "containers"} {
		for _, c := range spec[list].([]any) {
			c := c.(map[string]any)
			if names[c["name"].(string)] {
				t.Fatalf("container %s twice", c["name"])
			}
			names[c["name"].(string)] = true
			paths, envs := map[string]bool{}, map[string]bool{}
			for _, m := range asList(c["volumeMounts"]) {
				m := m.(map[string]any)
				if !volumes[m["name"].(string)] || paths[m["mountPath"].(string)] {
					t.Fatalf("container %s: mount %v", c["name"], m)
				}
				paths[m["mountPath"].(string)] = true
			}
			for _, e := range asList(c["env"]) {
				n := e.(map[string]any)["name"].(string)
				if envs[n] {
					t.Fatalf("container %s: env %s twice", c["name"], n)
				}
				envs[n] = true
			}
		}
	}
}

func asList(v any) []any {
	l, _ := v.([]any)
	return l
}

// An opted-in pod gets exactly this patch, and the pod after it is valid: the agent first among
// the init containers as a native sidecar with an exec startup probe, its token in a memory volume
// both share, the app's containers told where it is, the pod marked. A second admission of the
// pod it made (a reinvocation, or a copy) changes nothing.
func TestInjectorInjectsAnOptedInPodOnce(t *testing.T) {
	in := &injector{cfg: testInjector}
	res := admit(t, in, fixture(t, "admission-inject.json"))
	if !res.Allowed || res.PatchType == nil || *res.PatchType != "JSONPatch" || res.UID != "00000000-0000-4000-8000-000000000001" {
		t.Fatalf("not a patch: %+v", res)
	}
	var got, want any
	_ = json.Unmarshal(res.Patch, &got)
	if os.Getenv("ROLL_FIXTURES") == "write" {
		g, _ := json.MarshalIndent(got, "", "  ")
		_ = os.WriteFile("testdata/inject-patch.json", append(g, '\n'), 0o644)
	}
	if err := json.Unmarshal(fixture(t, "inject-patch.json"), &want); err != nil {
		t.Fatal(err)
	}
	g, _ := json.MarshalIndent(got, "", "  ")
	w, _ := json.MarshalIndent(want, "", "  ")
	if !bytes.Equal(g, w) {
		t.Fatalf("patch:\n%s\nwant (testdata/inject-patch.json):\n%s", g, w)
	}

	var review map[string]any
	_ = json.Unmarshal(fixture(t, "admission-inject.json"), &review)
	var ops []patchOp
	_ = json.Unmarshal(res.Patch, &ops)
	pod := applyPatch(t, review["request"].(map[string]any)["object"], ops).(map[string]any)
	checkPod(t, pod)
	spec := pod["spec"].(map[string]any)
	inits := spec["initContainers"].([]any)
	agent := inits[0].(map[string]any)
	if agent["name"] != agentName || agent["restartPolicy"] != "Always" || inits[1].(map[string]any)["name"] != "migrate" {
		t.Fatalf("the agent isn't the first init container, as a native sidecar: %v", inits)
	}
	if _, ok := agent["securityContext"].(map[string]any)["runAsUser"]; ok {
		t.Fatal("the pod's runAsUser covers the agent: it sets none of its own")
	}

	// Again, on the pod it made.
	review["request"].(map[string]any)["object"] = pod
	again, _ := json.Marshal(review)
	if res := admit(t, in, again); !res.Allowed || res.Patch != nil {
		t.Fatalf("a second admission changed the pod: %+v", res)
	}

	// A cluster before native sidecars is refused, saying why, never given a pod whose sidecar
	// would be a plain init container that never ends.
	old := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.WriteString(w, `{"major":"1","minor":"28","gitVersion":"v1.28.9"}`)
	}))
	defer old.Close()
	in.ready = nativeSidecars(&kube{api: old.URL, http: old.Client()})
	if res := admit(t, in, fixture(t, "admission-inject.json")); res.Allowed || !strings.Contains(res.Result.Message, "1.29") {
		t.Fatalf("a 1.28 cluster wasn't refused: %+v", res)
	}
}

// Containers that run as different users share the agent's files through a group, as Vault Agent
// Injector's do, only when the pod asks: with the pod's fsGroup and the containers it lists, the
// token file and the template's file are 0640 in that group (the sidecar runs as the first
// container's user and is told the group), the listed containers alone are told where they are and
// mount them, and the template reaches the sidecar only. The same pod with the default containers
// (all) is denied, saying how to opt in, since its fsGroup is a log shipper's too; naming the group
// in file-group opts in for all of them. A group the pod doesn't give every container is the
// sidecar's own runAsGroup, and a container without it is refused; with no group at all the pod is
// denied, saying how to share one. An inline template comes from the pod's own annotation.
func TestInjectorSharesFilesThroughTheGroupWhenContainersRunAsDifferentUsers(t *testing.T) {
	in := &injector{cfg: testInjector}
	res := admit(t, in, fixture(t, "admission-mixed-users.json"))
	if !res.Allowed || res.PatchType == nil {
		t.Fatalf("not a patch: %+v", res)
	}
	var got, want any
	_ = json.Unmarshal(res.Patch, &got)
	if os.Getenv("ROLL_FIXTURES") == "write" {
		g, _ := json.MarshalIndent(got, "", "  ")
		_ = os.WriteFile("testdata/inject-mixed-patch.json", append(g, '\n'), 0o644)
	}
	if err := json.Unmarshal(fixture(t, "inject-mixed-patch.json"), &want); err != nil {
		t.Fatal(err)
	}
	g, _ := json.MarshalIndent(got, "", "  ")
	w, _ := json.MarshalIndent(want, "", "  ")
	if !bytes.Equal(g, w) {
		t.Fatalf("patch:\n%s\nwant (testdata/inject-mixed-patch.json):\n%s", g, w)
	}

	injected := func(review map[string]any, res admissionResponse) (map[string]any, map[string]any) {
		t.Helper()
		var ops []patchOp
		_ = json.Unmarshal(res.Patch, &ops)
		pod := applyPatch(t, review["request"].(map[string]any)["object"], ops).(map[string]any)
		checkPod(t, pod)
		spec := pod["spec"].(map[string]any)
		return spec, spec["initContainers"].([]any)[0].(map[string]any)
	}
	load := func(edit func(meta, spec map[string]any)) (map[string]any, admissionResponse) {
		var review map[string]any
		_ = json.Unmarshal(fixture(t, "admission-mixed-users.json"), &review)
		obj := review["request"].(map[string]any)["object"].(map[string]any)
		edit(obj["metadata"].(map[string]any), obj["spec"].(map[string]any))
		b, _ := json.Marshal(review)
		return review, admit(t, in, b)
	}
	args := func(c map[string]any) string { return fmt.Sprint(c["args"]) }

	review, res := load(func(_, _ map[string]any) {})
	spec, agent := injected(review, res)
	if a := args(agent); !strings.Contains(a, "--write /run/roll/app.conf --template /run/roll-template/template --file-group 2000 --file-mode 0640") {
		t.Fatalf("the agent's flags: %s", a)
	}
	sc := agent["securityContext"].(map[string]any)
	if sc["runAsUser"] != float64(1000) || sc["runAsGroup"] != nil {
		t.Fatalf("the agent runs as the first container's user, in the pod's fsGroup: %v", sc)
	}
	for _, c := range spec["containers"].([]any) {
		c := c.(map[string]any)
		if c["name"] == "logs" {
			if c["volumeMounts"] != nil || c["env"] != nil {
				t.Fatalf("the unlisted container was given the agent: %v", c)
			}
			continue
		}
		env := map[string]any{}
		for _, e := range asList(c["env"]) {
			env[e.(map[string]any)["name"].(string)] = e.(map[string]any)["value"]
		}
		if env["ROLL_SECRETS_FILE"] != "/run/roll/app.conf" || env["ROLL_AGENT_TOKEN_FILE"] != agentTokenFile || env["ROLL_AGENT_URL"] != "http://127.0.0.1:2773" {
			t.Fatalf("container %s's env: %v", c["name"], env)
		}
		for _, m := range asList(c["volumeMounts"]) {
			if m.(map[string]any)["name"] == templateVolume {
				t.Fatalf("container %s mounts the template", c["name"])
			}
		}
	}

	// The fsGroup alone, with the default containers (all, the log shipper too): denied, saying how
	// to opt in.
	_, res = load(func(meta, _ map[string]any) {
		delete(meta["annotations"].(map[string]any), "secrets.roll.sh/containers")
	})
	if res.Allowed || res.Patch != nil || !strings.Contains(res.Result.Message, "web and worker run as different users (1000, 1001)") || !strings.Contains(res.Result.Message, "fsGroup (2000) only when the pod asks") || !strings.Contains(res.Result.Message, "secrets.roll.sh/file-group") {
		t.Fatalf("a pod of two users with only an fsGroup wasn't denied, saying how to opt in: %+v", res)
	}
	// The group named: every container is served, through it.
	review, res = load(func(meta, _ map[string]any) {
		ann := meta["annotations"].(map[string]any)
		delete(ann, "secrets.roll.sh/containers")
		ann["secrets.roll.sh/file-group"] = "2000"
	})
	spec, agent = injected(review, res)
	if !strings.Contains(args(agent), "--file-group 2000 --file-mode 0640") {
		t.Fatalf("the agent's flags: %s", args(agent))
	}
	for _, c := range spec["containers"].([]any) {
		if c := c.(map[string]any); len(asList(c["volumeMounts"])) != 1 {
			t.Fatalf("container %s wasn't given the agent: %v", c["name"], c)
		}
	}

	// An unlisted container can't take the injector's volumes by naming them itself.
	_, res = load(func(_, spec map[string]any) {
		logs := spec["containers"].([]any)[2].(map[string]any)
		logs["volumeMounts"] = []any{map[string]any{"name": agentVolume, "mountPath": "/agent"}}
	})
	if res.Allowed || !strings.Contains(res.Result.Message, "container logs already mounts a volume named roll-secrets-agent") {
		t.Fatalf("a container mounting the agent's volume by name wasn't refused: %+v", res)
	}

	// No group to share: denied, saying how.
	_, res = load(func(_, spec map[string]any) { delete(spec["securityContext"].(map[string]any), "fsGroup") })
	if res.Allowed || res.Patch != nil || !strings.Contains(res.Result.Message, "web and worker run as different users (1000, 1001)") || !strings.Contains(res.Result.Message, "fsGroup") {
		t.Fatalf("a pod of two users with no group wasn't denied, saying so: %+v", res)
	}

	// A group from the annotation, which only the worker has (its runAsGroup): the agent is given
	// it itself. A container of another user without it is refused.
	review, res = load(func(meta, spec map[string]any) {
		delete(spec["securityContext"].(map[string]any), "fsGroup")
		meta["annotations"].(map[string]any)["secrets.roll.sh/file-group"] = "4000"
		worker := spec["containers"].([]any)[1].(map[string]any)
		worker["securityContext"].(map[string]any)["runAsGroup"] = 4000
	})
	if _, agent := injected(review, res); agent["securityContext"].(map[string]any)["runAsGroup"] != float64(4000) || !strings.Contains(args(agent), "--file-group 4000") {
		t.Fatalf("the agent wasn't given the annotation's group: %v", agent)
	}
	_, res = load(func(meta, spec map[string]any) {
		delete(spec["securityContext"].(map[string]any), "fsGroup")
		meta["annotations"].(map[string]any)["secrets.roll.sh/file-group"] = "4000"
	})
	if res.Allowed || !strings.Contains(res.Result.Message, "container worker runs as user 1001 without group 4000") {
		t.Fatalf("a container without the group wasn't refused: %+v", res)
	}

	// An inline template: a downward API file of the pod's own annotation, for the sidecar only.
	review, res = load(func(meta, _ map[string]any) {
		ann := meta["annotations"].(map[string]any)
		delete(ann, "secrets.roll.sh/template-configmap")
		ann["secrets.roll.sh/template"] = "DATABASE_URL={{ .DATABASE_URL | shell }}\n"
	})
	spec, _ = injected(review, res)
	var found bool
	for _, v := range spec["volumes"].([]any) {
		if v := v.(map[string]any); v["name"] == templateVolume {
			found = fmt.Sprint(v["projected"]) == "map[sources:[map[downwardAPI:map[items:[map[fieldRef:map[fieldPath:metadata.annotations['secrets.roll.sh/template']] path:template]]]]]]"
		}
	}
	if !found {
		t.Fatalf("no downward API template volume: %v", spec["volumes"])
	}
}

// Several templates: template.NAME and template-configmap.NAME each render to /run/roll/NAME
// beside the pod's own template, through one projected volume the sidecar alone mounts (the
// annotations' as downward API files, a ConfigMap's keys together), each named once on the agent's
// command line. A file named twice, a bad name, an empty template and more than 32 files (write's
// too) are refused.
func TestInjectorRendersSeveralTemplates(t *testing.T) {
	in := &injector{cfg: testInjector}
	load := func(edit func(ann map[string]any)) (map[string]any, admissionResponse) {
		var review map[string]any
		_ = json.Unmarshal(fixture(t, "admission-mixed-users.json"), &review)
		obj := review["request"].(map[string]any)["object"].(map[string]any)
		edit(obj["metadata"].(map[string]any)["annotations"].(map[string]any))
		b, _ := json.Marshal(review)
		return review, admit(t, in, b)
	}
	review, res := load(func(ann map[string]any) {
		ann["secrets.roll.sh/template.extra.yaml"] = "a: {{ .A | yaml }}\n{{ range . }}{{ .Key }}: {{ .Value | yaml }}\n{{ end }}"
		ann["secrets.roll.sh/template-configmap.nginx.conf"] = "web-templates/nginx.conf.tmpl"
	})
	if !res.Allowed || res.PatchType == nil {
		t.Fatalf("not a patch: %+v", res)
	}
	var ops []patchOp
	_ = json.Unmarshal(res.Patch, &ops)
	pod := applyPatch(t, review["request"].(map[string]any)["object"], ops).(map[string]any)
	checkPod(t, pod)
	spec := pod["spec"].(map[string]any)
	agent := spec["initContainers"].([]any)[0].(map[string]any)
	if a := fmt.Sprint(agent["args"]); !strings.Contains(a, "--write /run/roll/app.conf --template /run/roll-template/template --render /run/roll-template/named/nginx.conf=/run/roll/nginx.conf --render /run/roll-template/named/extra.yaml=/run/roll/extra.yaml --file-group 2000") {
		t.Fatalf("the agent's flags: %s", a)
	}
	var volume any
	for _, v := range spec["volumes"].([]any) {
		if v := v.(map[string]any); v["name"] == templateVolume {
			volume = v["projected"]
		}
	}
	if got := fmt.Sprint(volume); got != "map[sources:[map[downwardAPI:map[items:[map[fieldRef:map[fieldPath:metadata.annotations['secrets.roll.sh/template.extra.yaml']] path:named/extra.yaml]]]] map[configMap:map[items:[map[key:app.conf.tmpl path:template] map[key:nginx.conf.tmpl path:named/nginx.conf]] name:web-templates]]]]" {
		t.Fatalf("the template volume: %s", got)
	}
	for _, c := range spec["containers"].([]any) {
		for _, m := range asList(c.(map[string]any)["volumeMounts"]) {
			if m.(map[string]any)["name"] == templateVolume {
				t.Fatalf("container %s mounts the templates", c.(map[string]any)["name"])
			}
		}
	}

	many := func(ann map[string]any) {
		for i := 0; i < maxFiles; i++ {
			ann[fmt.Sprintf("secrets.roll.sh/template.f%d", i)] = "{{ .A }}"
		}
	}
	// write's file counts too: 32 named templates beside it are 33 files.
	manyAndWrite := func(ann map[string]any) {
		delete(ann, "secrets.roll.sh/template-configmap")
		delete(ann, "secrets.roll.sh/template-output")
		ann["secrets.roll.sh/write"] = "dotenv"
		many(ann)
	}
	for _, c := range []struct {
		edit func(ann map[string]any)
		says string
	}{
		{func(ann map[string]any) { ann["secrets.roll.sh/template.app.conf"] = "{{ .A }}" }, "/run/roll/app.conf is named twice"},
		{func(ann map[string]any) {
			ann["secrets.roll.sh/template.x"] = "{{ .A }}"
			ann["secrets.roll.sh/template-configmap.x"] = "web-templates/x"
		}, "/run/roll/x is named twice"},
		{func(ann map[string]any) { ann["secrets.roll.sh/template.agent-token"] = "{{ .A }}" }, "not agent-token"},
		{func(ann map[string]any) { ann["secrets.roll.sh/template.x"] = "" }, "1 byte to 16 KiB"},
		{func(ann map[string]any) { ann["secrets.roll.sh/template-configmap.x"] = "no-key" }, "NAME/KEY"},
		{many, "33 files for the agent to write"},
		{manyAndWrite, "33 files for the agent to write"},
	} {
		if _, res := load(c.edit); res.Allowed || res.Patch != nil || !strings.Contains(res.Result.Message, c.says) {
			t.Fatalf("wanted a refusal saying %q: %+v", c.says, res)
		}
	}
	// write's file and named templates side by side.
	_, res = load(func(ann map[string]any) {
		delete(ann, "secrets.roll.sh/template-configmap")
		delete(ann, "secrets.roll.sh/template-output")
		ann["secrets.roll.sh/write"] = "dotenv"
		ann["secrets.roll.sh/template.app.conf"] = "{{ .A }}"
	})
	if !res.Allowed || !bytes.Contains(res.Patch, []byte("--write-format\",\"dotenv\",\"--render\",\"/run/roll-template/named/app.conf=/run/roll/app.conf")) {
		t.Fatalf("write and a named template: %+v %s", res, res.Patch)
	}
}

// mode: init (a job, a batch pod) gets exactly this patch: the agent as a plain init container
// (no restartPolicy, no probe) running `agent --once` with the pod's files and its certificate in
// /run/roll, so it writes them, exits, and the app starts after; the containers mount the files
// read-only and are told only where the file is (nothing listens, there's no token). It needs no
// native sidecars, so a 1.28 cluster takes it. A port or a prefetch (nothing listens), a pod with
// no file, a bad mode, a certificate's directory named twice, and a certificate with no lifetime
// (nothing renews it) are denied, naming why.
func TestInjectorInitModeWritesTheFilesOnceBeforeTheApp(t *testing.T) {
	old := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.WriteString(w, `{"major":"1","minor":"28","gitVersion":"v1.28.9"}`)
	}))
	defer old.Close()
	in := &injector{cfg: testInjector, ready: nativeSidecars(&kube{api: old.URL, http: old.Client()})}
	load := func(edit func(ann map[string]any)) (map[string]any, admissionResponse) {
		var review map[string]any
		_ = json.Unmarshal(fixture(t, "admission-inject.json"), &review)
		ann := review["request"].(map[string]any)["object"].(map[string]any)["metadata"].(map[string]any)["annotations"].(map[string]any)
		ann["secrets.roll.sh/mode"] = "init"
		ann["secrets.roll.sh/cert.tls"] = "mesh:web.shop.svc.internal,10.0.0.5"
		ann["secrets.roll.sh/cert-lifetime"] = "7d"
		edit(ann)
		b, _ := json.Marshal(review)
		return review, admit(t, in, b)
	}
	review, res := load(func(map[string]any) {})
	if !res.Allowed || res.PatchType == nil {
		t.Fatalf("not a patch: %+v", res)
	}
	var got, want any
	_ = json.Unmarshal(res.Patch, &got)
	if os.Getenv("ROLL_FIXTURES") == "write" {
		g, _ := json.MarshalIndent(got, "", "  ")
		_ = os.WriteFile("testdata/inject-init-patch.json", append(g, '\n'), 0o644)
	}
	if err := json.Unmarshal(fixture(t, "inject-init-patch.json"), &want); err != nil {
		t.Fatal(err)
	}
	g, _ := json.MarshalIndent(got, "", "  ")
	w, _ := json.MarshalIndent(want, "", "  ")
	if !bytes.Equal(g, w) {
		t.Fatalf("patch:\n%s\nwant (testdata/inject-init-patch.json):\n%s", g, w)
	}
	var ops []patchOp
	_ = json.Unmarshal(res.Patch, &ops)
	pod := applyPatch(t, review["request"].(map[string]any)["object"], ops).(map[string]any)
	checkPod(t, pod)
	spec := pod["spec"].(map[string]any)
	agent := spec["initContainers"].([]any)[0].(map[string]any)
	_, restarts := agent["restartPolicy"]
	_, probed := agent["startupProbe"]
	if agent["name"] != agentName || restarts || probed || spec["initContainers"].([]any)[1].(map[string]any)["name"] != "migrate" {
		t.Fatalf("the agent isn't the first init container, a plain one: %v", agent)
	}
	if a := fmt.Sprint(agent["args"]); !strings.Contains(a, "agent --once --write /run/roll/secrets.env --write-format dotenv --cert mesh:web.shop.svc.internal,10.0.0.5=/run/roll/tls --cert-lifetime 7d]") || strings.Contains(a, "--port") || strings.Contains(a, "--token-file") {
		t.Fatalf("the agent's flags: %s", a)
	}
	for _, c := range append(spec["initContainers"].([]any)[1:], spec["containers"].([]any)...) {
		c := c.(map[string]any)
		for _, e := range asList(c["env"]) {
			if n := e.(map[string]any)["name"]; n == "ROLL_AGENT_URL" || n == "ROLL_AGENT_TOKEN_FILE" {
				t.Fatalf("container %s is told %s, but nothing listens", c["name"], n)
			}
		}
	}

	for _, c := range []struct {
		edit func(ann map[string]any)
		says string
	}{
		{func(ann map[string]any) { ann["secrets.roll.sh/port"] = "2774" }, "secrets.roll.sh/port: with secrets.roll.sh/mode: init"},
		{func(ann map[string]any) { ann["secrets.roll.sh/prefetch"] = "production:/" }, "secrets.roll.sh/prefetch: with secrets.roll.sh/mode: init"},
		{func(ann map[string]any) {
			delete(ann, "secrets.roll.sh/write")
			delete(ann, "secrets.roll.sh/cert.tls")
			delete(ann, "secrets.roll.sh/cert-lifetime")
		}, "name them with"},
		{func(ann map[string]any) { ann["secrets.roll.sh/mode"] = "daemon" }, "sidecar or init"},
		{func(ann map[string]any) { ann["secrets.roll.sh/template.tls"] = "{{ .A }}" }, "/run/roll/tls is named twice"},
		{func(ann map[string]any) { ann["secrets.roll.sh/cert.tls"] = "mesh" }, "CA:NAMES"},
		{func(ann map[string]any) { ann["secrets.roll.sh/cert.tls"] = "mesh:a b" }, "CA:NAMES"},
		{func(ann map[string]any) { delete(ann, "secrets.roll.sh/cert-lifetime") }, "never renewed"},
		{func(ann map[string]any) { ann["secrets.roll.sh/cert-lifetime"] = "1y" }, "90m, 24h, 7d"},
	} {
		if _, res := load(c.edit); res.Allowed || res.Patch != nil || !strings.Contains(res.Result.Message, c.says) {
			t.Fatalf("wanted a refusal saying %q: %+v", c.says, res)
		}
	}
	// As a sidecar, the same certificate is kept up to date: the agent listens and renews it.
	_, res = load(func(ann map[string]any) { delete(ann, "secrets.roll.sh/mode") })
	if res.Allowed || !strings.Contains(res.Result.Message, "1.29") {
		t.Fatalf("a sidecar on 1.28 wasn't refused: %+v", res)
	}
	in.ready = nil
	_, res = load(func(ann map[string]any) { ann["secrets.roll.sh/mode"] = "sidecar" })
	if !res.Allowed || !bytes.Contains(res.Patch, []byte(`"--cert","mesh:web.shop.svc.internal,10.0.0.5=/run/roll/tls"`)) || !bytes.Contains(res.Patch, []byte(`"restartPolicy":"Always"`)) {
		t.Fatalf("a sidecar with a certificate: %+v %s", res, res.Patch)
	}
}

// A pod without the label is left alone, whatever its annotations say; so is anything in
// kube-system.
func TestInjectorLeavesAPodThatDidntOptInAlone(t *testing.T) {
	in := &injector{cfg: testInjector}
	if res := admit(t, in, fixture(t, "admission-no-opt-in.json")); !res.Allowed || res.Patch != nil || res.Result != nil {
		t.Fatalf("touched a pod that didn't opt in: %+v", res)
	}
	var review map[string]any
	_ = json.Unmarshal(fixture(t, "admission-inject.json"), &review)
	review["request"].(map[string]any)["namespace"] = "kube-system"
	b, _ := json.Marshal(review)
	if res := admit(t, in, b); !res.Allowed || res.Patch != nil {
		t.Fatalf("touched a pod in kube-system: %+v", res)
	}
}

// A bad annotation denies the pod with a message naming it: never a pod half injected.
func TestInjectorDeniesABadAnnotationNamingIt(t *testing.T) {
	in := &injector{cfg: testInjector}
	res := admit(t, in, fixture(t, "admission-bad-annotation.json"))
	if res.Allowed || res.Patch != nil || res.Result == nil || !strings.Contains(res.Result.Message, "secrets.roll.sh/port") {
		t.Fatalf("not denied, naming the annotation: %+v", res)
	}
}

// The injector's TLS: a CA and serving certificate it made, which the API server verifies for its
// Service's name, written into its own MutatingWebhookConfiguration's caBundle: only that object,
// only the webhook that calls its Service, and not again once it's there.
func TestInjectorTLSBootstrapPatchesOnlyItsOwnWebhook(t *testing.T) {
	const own = "/apis/admissionregistration.k8s.io/v1/mutatingwebhookconfigurations/roll-secrets-injector"
	var mu sync.Mutex
	var seen []string
	cfg := map[string]any{"webhooks": []any{
		map[string]any{"name": "pods.secrets.roll.sh", "clientConfig": map[string]any{"service": map[string]any{"name": "roll-secrets-injector", "namespace": "roll-system"}}},
		map[string]any{"name": "other.example.test", "clientConfig": map[string]any{"caBundle": "ZmFrZQ==", "service": map[string]any{"name": "other", "namespace": "roll-system"}}},
	}}
	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		mu.Lock()
		defer mu.Unlock()
		seen = append(seen, r.Method+" "+r.URL.Path)
		if r.URL.Path != own {
			w.WriteHeader(403)
			return
		}
		switch r.Method {
		case http.MethodGet:
			_ = json.NewEncoder(w).Encode(cfg)
		case http.MethodPatch:
			if r.Header.Get("Content-Type") != "application/json-patch+json" {
				w.WriteHeader(415)
				return
			}
			var ops []patchOp
			_ = json.NewDecoder(r.Body).Decode(&ops)
			applyPatch(t, cfg, ops)
			_ = json.NewEncoder(w).Encode(cfg)
		}
	}))
	defer api.Close()
	k := &kube{api: api.URL, http: api.Client()}

	cert, caPEM, err := selfSigned("roll-secrets-injector", "roll-system", time.Now())
	if err != nil {
		t.Fatal(err)
	}
	for range 2 {
		if _, err := patchCABundle(context.Background(), k, "roll-secrets-injector", "roll-secrets-injector", "roll-system", caPEM); err != nil {
			t.Fatal(err)
		}
	}
	if got := strings.Join(seen, ", "); got != "GET "+own+", PATCH "+own+", GET "+own {
		t.Fatalf("calls: %s", got)
	}
	hooks := cfg["webhooks"].([]any)
	ours := hooks[0].(map[string]any)["clientConfig"].(map[string]any)["caBundle"]
	if ours != base64.StdEncoding.EncodeToString(caPEM) || hooks[1].(map[string]any)["clientConfig"].(map[string]any)["caBundle"] != "ZmFrZQ==" {
		t.Fatalf("caBundles: %v", hooks)
	}

	// The API server's side: the caBundle verifies the webhook for its Service's name, and the
	// webhook answers a review over it.
	srv := httptest.NewUnstartedServer(&injector{cfg: testInjector})
	srv.TLS = &tls.Config{Certificates: []tls.Certificate{cert}, MinVersion: tls.VersionTLS12}
	srv.StartTLS()
	defer srv.Close()
	pool := x509.NewCertPool()
	pool.AppendCertsFromPEM(caPEM)
	client := &http.Client{Transport: &http.Transport{TLSClientConfig: &tls.Config{RootCAs: pool, ServerName: "roll-secrets-injector.roll-system.svc"}}}
	res, err := client.Post(srv.URL+"/mutate", "application/json", bytes.NewReader(fixture(t, "admission-no-opt-in.json")))
	if err != nil {
		t.Fatal(err)
	}
	res.Body.Close()
	if res.StatusCode != 200 {
		t.Fatalf("status %d", res.StatusCode)
	}
}
