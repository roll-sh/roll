package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/roll-sh/roll/sdk/go/secrets"
)

// A cluster as the operator sees it: two RollSecrets, and a Secret someone else made.
type fakeKube struct {
	mu      sync.Mutex
	rs      []rollSecret
	secrets map[string]*secretObj // ns/name
	writes  int
	status  map[string]rollStatus // ns/name
	// Workloads restarted (spec.rolloutRestart): their paths.
	restarted []string
	// Workloads by path, with their annotations (roll.sh/restart-on).
	workloads map[string]map[string]string
	// Service accounts by ns/name, with their annotations (roll.sh/rollsecrets); the ones a token
	// was requested for; the events recorded ("ns/RollSecret reason: message").
	accounts      map[string]map[string]string
	tokenRequests []string
	events        []string
	// Set: RBAC as namespaced Roles grant it, RollSecrets listed only in these namespaces (403
	// cluster-wide and elsewhere).
	roles []string
}

func (f *fakeKube) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	f.mu.Lock()
	defer f.mu.Unlock()
	write := func(code int, v any) {
		w.WriteHeader(code)
		if v != nil {
			_ = json.NewEncoder(w).Encode(v)
		}
	}
	p := r.URL.Path
	switch {
	case strings.HasPrefix(p, "/apis/roll.sh/v1/namespaces/") && strings.HasSuffix(p, "/rollsecrets") && r.Method == http.MethodGet:
		ns := strings.Split(p, "/")[5]
		if f.roles != nil && !slices.Contains(f.roles, ns) {
			write(403, map[string]string{"message": "forbidden"})
			return
		}
		items := []rollSecret{}
		for _, rs := range f.rs {
			if rs.Metadata.Namespace == ns {
				rs.Status = f.status[ns+"/"+rs.Metadata.Name]
				items = append(items, rs)
			}
		}
		write(200, map[string]any{"items": items})
	case p == "/apis/roll.sh/v1/rollsecrets" && f.roles != nil:
		write(403, map[string]string{"message": "forbidden"})
	case p == "/apis/roll.sh/v1/rollsecrets":
		for i := range f.rs {
			f.rs[i].Status = f.status[f.rs[i].Metadata.Namespace+"/"+f.rs[i].Metadata.Name]
		}
		write(200, map[string]any{"items": f.rs})
	case strings.HasSuffix(p, "/status") && r.Method == http.MethodPatch:
		var b struct {
			Status rollStatus `json:"status"`
		}
		_ = json.NewDecoder(r.Body).Decode(&b)
		parts := strings.Split(p, "/") // /apis/roll.sh/v1/namespaces/{ns}/rollsecrets/{name}/status
		f.status[parts[5]+"/"+parts[7]] = b.Status
		write(200, nil)
	case strings.HasPrefix(p, "/apis/apps/v1/namespaces/") && r.Method == http.MethodGet:
		ann, ok := f.workloads[p]
		if !ok {
			write(404, map[string]string{"message": "not found"})
			return
		}
		write(200, map[string]any{"metadata": map[string]any{"annotations": ann}})
	case strings.HasPrefix(p, "/apis/apps/v1/namespaces/") && r.Method == http.MethodPatch:
		var b map[string]any
		_ = json.NewDecoder(r.Body).Decode(&b)
		ann := b["spec"].(map[string]any)["template"].(map[string]any)["metadata"].(map[string]any)["annotations"].(map[string]any)
		if ann["roll.sh/restartedAt"] == nil {
			write(400, map[string]string{"message": "no restart annotation"})
			return
		}
		f.restarted = append(f.restarted, p)
		write(200, nil)
	case strings.HasSuffix(p, "/token") && strings.Contains(p, "/serviceaccounts/") && r.Method == http.MethodPost:
		// A TokenRequest: the token names the service account it's for and its audience.
		var b struct {
			Spec struct {
				Audiences []string `json:"audiences"`
			} `json:"spec"`
		}
		_ = json.NewDecoder(r.Body).Decode(&b)
		parts := strings.Split(strings.TrimPrefix(p, "/api/v1/namespaces/"), "/") // {ns}/serviceaccounts/{sa}/token
		f.tokenRequests = append(f.tokenRequests, parts[0]+"/"+parts[2])
		write(200, map[string]any{"status": map[string]string{"token": "sa:" + parts[0] + ":" + parts[2] + ":" + strings.Join(b.Spec.Audiences, ",")}})
	case strings.Contains(p, "/serviceaccounts/") && r.Method == http.MethodGet:
		parts := strings.Split(strings.TrimPrefix(p, "/api/v1/namespaces/"), "/") // {ns}/serviceaccounts/{sa}
		ann, ok := f.accounts[parts[0]+"/"+parts[2]]
		if !ok {
			write(404, map[string]string{"message": "not found"})
			return
		}
		write(200, map[string]any{"metadata": map[string]any{"name": parts[2], "annotations": ann}})
	case strings.HasSuffix(p, "/events") && r.Method == http.MethodPost:
		var e struct {
			Type, Reason, Message string
			InvolvedObject        struct{ Kind, Namespace, Name string }
		}
		_ = json.NewDecoder(r.Body).Decode(&e)
		f.events = append(f.events, e.InvolvedObject.Namespace+"/"+e.InvolvedObject.Kind+"/"+e.InvolvedObject.Name+" "+e.Type+" "+e.Reason+": "+e.Message)
		write(201, nil)
	case strings.HasPrefix(p, "/api/v1/namespaces/"):
		parts := strings.Split(strings.TrimPrefix(p, "/api/v1/namespaces/"), "/") // {ns}/secrets[/{name}]
		ns := parts[0]
		switch r.Method {
		case http.MethodGet:
			s := f.secrets[ns+"/"+parts[2]]
			if s == nil {
				write(404, map[string]string{"message": "not found"})
				return
			}
			write(200, s)
		case http.MethodPost, http.MethodPut:
			var s secretObj
			_ = json.NewDecoder(r.Body).Decode(&s)
			f.writes++
			s.Metadata.ResourceVersion = "rv" + strings.Repeat("1", f.writes)
			f.secrets[ns+"/"+s.Metadata.Name] = &s
			write(200, s)
		}
	default:
		write(404, map[string]string{"message": "no route " + p})
	}
}

// rolld for a workload identity: its login's token ends when rolld says so. With delta it answers
// `…/values/delta` as rolld does (otherwise it's an older rolld).
type fakeRolld struct {
	mu     sync.Mutex
	logins int
	live   string // the token that works
	digest string
	value  string
	extra  map[string]string // keys beside DB_URL
	reads  int               // full reads (`…/values`)
	// dynamic keys are issued only to a read without dynamic=false; issued counts those reads.
	dynamic map[string]string
	issued  int

	delta    bool
	basis    string
	fullSets int      // delta reads answered with the full set
	sent     []string // the keys the last delta read answered
}

// stamp is a key's stamp: it moves when the key's value does.
func stamp(k, v string) string {
	h := sha256.Sum256([]byte(k + "\x00" + v))
	return hex.EncodeToString(h[:8])
}

func (f *fakeRolld) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	f.mu.Lock()
	defer f.mu.Unlock()
	write := func(code int, v any) {
		w.WriteHeader(code)
		_ = json.NewEncoder(w).Encode(v)
	}
	if r.URL.Path == "/v1/secrets/login" {
		var b map[string]string
		_ = json.NewDecoder(r.Body).Decode(&b)
		// The cluster's identity takes the operator's own token; team-a's only team-a's app account.
		ok := b["identity"] == "idn_cluster" && b["token"] == "projected-sa-token" || b["identity"] == "idn_team_a" && strings.HasPrefix(b["token"], "sa:team-a:app:http")
		if !ok {
			write(401, map[string]string{"error": "no identity takes this token"})
			return
		}
		f.logins++
		f.live = "rlt_login" + strings.Repeat("x", f.logins)
		write(200, map[string]string{"token": f.live, "project": "prj_a"})
		return
	}
	if r.Header.Get("Authorization") != "Bearer "+f.live {
		write(401, map[string]string{"error": "this token ended"})
		return
	}
	switch r.URL.Path {
	case "/v1/secrets/projects/prj_a/environments/production/digest":
		// A long poll answers once the digest moves (held here at most 3 s, not 25), or ends when
		// the operator hangs up (so closing the server doesn't wait out a held poll).
		if since := r.URL.Query().Get("since"); since != "" && r.URL.Query().Get("wait") != "" {
			for until := time.Now().Add(3 * time.Second); f.digest == since && time.Now().Before(until) && r.Context().Err() == nil; {
				f.mu.Unlock()
				time.Sleep(20 * time.Millisecond)
				f.mu.Lock()
			}
		}
		write(200, map[string]string{"digest": f.digest})
	case "/v1/secrets/projects/prj_a/environments/production/values":
		f.reads++
		write(200, map[string]any{"values": f.values(), "problems": []any{}})
	case "/v1/secrets/projects/prj_a/environments/production/values/delta":
		if !f.delta {
			write(404, map[string]string{"error": "no route"})
			return
		}
		var claim struct {
			Basis  string            `json:"basis"`
			Stamps map[string]string `json:"stamps"`
		}
		_ = json.NewDecoder(r.Body).Decode(&claim)
		full := claim.Basis != f.basis
		if full {
			f.fullSets++
		}
		values, stamps, removed := map[string]string{}, map[string]string{}, []string{}
		all, left := f.values(), []string{}
		for k, v := range f.dynamic {
			if r.URL.Query().Get("dynamic") == "false" {
				left = append(left, k)
			} else {
				all[k] = v
				f.issued++
			}
		}
		f.sent = nil
		for k, v := range all {
			if full || claim.Stamps[k] != stamp(k, v) {
				values[k], stamps[k] = v, stamp(k, v)
				f.sent = append(f.sent, k)
			}
		}
		for k := range claim.Stamps {
			if _, ok := all[k]; !ok && !full {
				removed = append(removed, k)
			}
		}
		write(200, map[string]any{"delta": !full, "digest": f.digest, "basis": f.basis, "values": values, "stamps": stamps, "removed": removed, "problems": []any{}, "dynamic": left})
	default:
		write(404, map[string]string{"error": "no route"})
	}
}

func (f *fakeRolld) values() map[string]string {
	m := map[string]string{"DB_URL": f.value}
	for k, v := range f.extra {
		m[k] = v
	}
	return m
}

func TestTheOperatorKeepsItsSecretsInStepAndTouchesNoOtherSecret(t *testing.T) {
	kubeAPI := &fakeKube{secrets: map[string]*secretObj{}, status: map[string]rollStatus{}, workloads: map[string]map[string]string{
		"/apis/apps/v1/namespaces/apps/deployments/web":   {"roll.sh/restart-on": "other, web"},
		"/apis/apps/v1/namespaces/apps/deployments/admin": {}, // not opted in
	}}
	kubeAPI.secrets["apps/taken"] = &secretObj{Metadata: meta{Name: "taken", Namespace: "apps"}, Data: map[string][]byte{"MINE": []byte("keep")}}
	for _, n := range []struct{ name, secret string }{{"web", ""}, {"clash", "taken"}} {
		var rs rollSecret
		rs.Metadata = meta{Name: n.name, Namespace: "apps", UID: "uid-" + n.name, Generation: 1}
		rs.Spec.Environment, rs.Spec.SecretName = "production", n.secret
		if n.name == "web" {
			// A workload that's gone, one that didn't opt in, and one that did.
			rs.Spec.RolloutRestart = []restartTarget{{Kind: "Deployment", Name: "gone"}, {Kind: "Deployment", Name: "admin"}, {Kind: "Deployment", Name: "web"}}
		}
		kubeAPI.rs = append(kubeAPI.rs, rs)
	}
	rolld := &fakeRolld{digest: "d1", value: "postgres://db/one"}
	k8s, roll := httptest.NewServer(kubeAPI), httptest.NewServer(rolld)
	defer k8s.Close()
	defer roll.Close()
	o := &operator{
		kube: &kube{api: k8s.URL, token: "sa", http: http.DefaultClient}, api: roll.URL, identity: "idn_cluster",
		oidc: func() (string, error) { return "projected-sa-token", nil }, now: time.Now, clients: map[string]*secrets.Client{},
		namespaces: map[string]bool{"apps": true},
	}
	ctx := context.Background()

	if err := o.pass(ctx); err != nil {
		t.Fatal(err)
	}
	web := kubeAPI.secrets["apps/web"]
	if web == nil || string(web.Data["DB_URL"]) != "postgres://db/one" || web.Metadata.OwnerReferences[0].UID != "uid-web" || web.Metadata.Labels[managedLabel] != managedValue {
		t.Fatalf("the Secret: %+v", web)
	}
	if st := kubeAPI.status["apps/web"]; st.Digest != "d1" || st.Keys != 1 || st.Error != "" {
		t.Fatalf("its status: %+v", st)
	}
	if st := kubeAPI.status["apps/clash"]; !strings.Contains(st.Error, "isn't this RollSecret's") || string(kubeAPI.secrets["apps/taken"].Data["MINE"]) != "keep" {
		t.Fatalf("someone else's Secret: %+v %+v", st, kubeAPI.secrets["apps/taken"])
	}

	// Nothing changed: nothing written.
	writes := kubeAPI.writes
	if err := o.pass(ctx); err != nil || kubeAPI.writes != writes {
		t.Fatalf("an unchanged environment wrote %d times (%v)", kubeAPI.writes-writes, err)
	}

	// Other tools label and annotate it (Reloader, Argo CD): an update keeps what they put there.
	kubeAPI.mu.Lock()
	web.Metadata.Labels["app.kubernetes.io/part-of"] = "shop"
	web.Metadata.Annotations = map[string]string{"reloader.stakater.com/match": "true"}
	kubeAPI.mu.Unlock()
	// The environment changed, and the login's token ended meanwhile: logged in again, updated.
	rolld.mu.Lock()
	rolld.digest, rolld.value, rolld.live = "d2", "postgres://db/two", "ended"
	rolld.mu.Unlock()
	if err := o.pass(ctx); err != nil {
		t.Fatal(err)
	}
	if got := string(kubeAPI.secrets["apps/web"].Data["DB_URL"]); got != "postgres://db/two" || rolld.logins != 2 {
		t.Fatalf("after the change: %q, %d logins", got, rolld.logins)
	}
	if m := kubeAPI.secrets["apps/web"].Metadata; m.Labels["app.kubernetes.io/part-of"] != "shop" || m.Annotations["reloader.stakater.com/match"] != "true" || m.Labels[managedLabel] != managedValue {
		t.Fatalf("others' labels and annotations after an update: %+v", m)
	}
	// What reads it and opted in restarted on the change (past one that's gone), and not when the
	// Secret was first made; the rest wait in the status.
	if len(kubeAPI.restarted) != 1 || kubeAPI.restarted[0] != "/apis/apps/v1/namespaces/apps/deployments/web" {
		t.Fatalf("restarted: %v", kubeAPI.restarted)
	}
	if st := kubeAPI.status["apps/web"]; st.PendingRestarts != "Deployment/gone,Deployment/admin" || !strings.Contains(st.RestartError, "doesn't name RollSecret web") || st.Error != "" {
		t.Fatalf("pending: %+v", st)
	}
	// One comes back: the next pass restarts it, though the data hasn't changed since.
	kubeAPI.mu.Lock()
	kubeAPI.workloads["/apis/apps/v1/namespaces/apps/deployments/gone"] = map[string]string{"roll.sh/restart-on": "web"}
	kubeAPI.mu.Unlock()
	if err := o.pass(ctx); err != nil || len(kubeAPI.restarted) != 2 || kubeAPI.status["apps/web"].PendingRestarts != "Deployment/admin" {
		t.Fatalf("retried: %v %+v (%v)", kubeAPI.restarted, kubeAPI.status["apps/web"], err)
	}
	kubeAPI.mu.Lock()
	kubeAPI.workloads["/apis/apps/v1/namespaces/apps/deployments/admin"] = map[string]string{"roll.sh/restart-on": "web"}
	kubeAPI.mu.Unlock()
	if err := o.pass(ctx); err != nil || len(kubeAPI.restarted) != 3 || kubeAPI.status["apps/web"].PendingRestarts != "" {
		t.Fatalf("all done: %v %+v (%v)", kubeAPI.restarted, kubeAPI.status["apps/web"], err)
	}
	// The digest moving with the same values (a key rewritten as it was) restarts nothing.
	rolld.mu.Lock()
	rolld.digest = "d3"
	rolld.mu.Unlock()
	if err := o.pass(ctx); err != nil || len(kubeAPI.restarted) != 3 {
		t.Fatalf("restarted on unchanged data: %v (%v)", kubeAPI.restarted, err)
	}
}

// A change reaches the Secret within seconds, without waiting for the interval: each RollSecret's
// digest is long-polled between passes.
func TestAChangeReachesTheSecretWithoutWaitingForTheInterval(t *testing.T) {
	kubeAPI := &fakeKube{secrets: map[string]*secretObj{}, status: map[string]rollStatus{}}
	var rs rollSecret
	rs.Metadata = meta{Name: "web", Namespace: "apps", UID: "uid-web", Generation: 1}
	rs.Spec.Environment = "production"
	kubeAPI.rs = append(kubeAPI.rs, rs)
	rolld := &fakeRolld{digest: "d1", value: "postgres://db/one"}
	k8s, roll := httptest.NewServer(kubeAPI), httptest.NewServer(rolld)
	defer k8s.Close()
	defer roll.Close()
	o := &operator{
		kube: &kube{api: k8s.URL, token: "sa", http: http.DefaultClient}, api: roll.URL, identity: "idn_cluster",
		oidc: func() (string, error) { return "projected-sa-token", nil }, now: time.Now, clients: map[string]*secrets.Client{},
		namespaces: map[string]bool{"apps": true}, every: time.Hour,
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	go o.run(ctx)
	value := func() string {
		kubeAPI.mu.Lock()
		defer kubeAPI.mu.Unlock()
		if s := kubeAPI.secrets["apps/web"]; s != nil {
			return string(s.Data["DB_URL"])
		}
		return ""
	}
	waitFor := func(want string) {
		for until := time.Now().Add(5 * time.Second); value() != want; time.Sleep(20 * time.Millisecond) {
			if time.Now().After(until) {
				t.Fatalf("the Secret holds %q, not %q", value(), want)
			}
		}
	}
	waitFor("postgres://db/one")
	time.Sleep(100 * time.Millisecond) // the watch is held
	rolld.mu.Lock()
	rolld.digest, rolld.value = "d2", "postgres://db/two"
	rolld.mu.Unlock()
	waitFor("postgres://db/two") // an hour's interval: only the watch could have
}

// Outside the operator's own namespaces a RollSecret logs in as a service account of its own
// namespace: creating one there can't borrow the operator's login, or another team's identity.
// And only as one that opted in to it (roll.sh/rollsecrets): creating a RollSecret isn't a way to
// act as every service account of the namespace.
func TestARollSecretElsewhereLogsInAsItsOwnNamespacesServiceAccount(t *testing.T) {
	kubeAPI := &fakeKube{secrets: map[string]*secretObj{}, status: map[string]rollStatus{}, accounts: map[string]map[string]string{
		"team-a/app":      {"roll.sh/rollsecrets": "other, web"},
		"team-a/deployer": {}, // reads production; hasn't opted in
		"team-b/app":      {"roll.sh/rollsecrets": "*"},
	}}
	add := func(ns, name, sa, identity string) {
		var rs rollSecret
		rs.Metadata = meta{Name: name, Namespace: ns, UID: "uid-" + ns + "-" + name, Generation: 1}
		rs.Spec.Environment, rs.Spec.ServiceAccountName, rs.Spec.Identity = "production", sa, identity
		kubeAPI.rs = append(kubeAPI.rs, rs)
	}
	add("team-a", "web", "app", "idn_team_a")
	add("team-b", "borrowed", "", "")            // the operator's own login
	add("team-b", "stolen", "app", "idn_team_a") // team-a's identity, team-b's account
	add("team-a", "unasked", "deployer", "idn_team_a")
	rolld := &fakeRolld{digest: "d1", value: "postgres://db/one"}
	k8s, roll := httptest.NewServer(kubeAPI), httptest.NewServer(rolld)
	defer k8s.Close()
	defer roll.Close()
	o := &operator{
		kube: &kube{api: k8s.URL, token: "sa", http: http.DefaultClient}, api: roll.URL, identity: "idn_cluster",
		oidc: func() (string, error) { return "projected-sa-token", nil }, now: time.Now, clients: map[string]*secrets.Client{},
		namespaces: map[string]bool{"roll-system": true},
	}
	if err := o.pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	if s := kubeAPI.secrets["team-a/web"]; s == nil || string(s.Data["DB_URL"]) != "postgres://db/one" {
		t.Fatalf("team-a's own account: %+v %+v", s, kubeAPI.status["team-a/web"])
	}
	if st := kubeAPI.status["team-b/borrowed"]; !strings.Contains(st.Error, "set spec.serviceAccountName") {
		t.Fatalf("the operator's login borrowed: %+v", st)
	}
	if st := kubeAPI.status["team-b/stolen"]; !strings.Contains(st.Error, "no identity takes this token") {
		t.Fatalf("another team's identity: %+v", st)
	}
	if len(kubeAPI.secrets) != 1 {
		t.Fatalf("Secrets written: %d", len(kubeAPI.secrets))
	}
	// The account that didn't opt in: no token for it, and the status, its Ready condition and an
	// event say which annotation it needs.
	notOptedIn := func(name string) {
		t.Helper()
		st := kubeAPI.status["team-a/"+name]
		want := "its roll.sh/rollsecrets annotation doesn't name RollSecret " + name
		if !strings.Contains(st.Error, want) || len(st.Conditions) != 1 || st.Conditions[0].Type != "Ready" || st.Conditions[0].Status != "False" ||
			st.Conditions[0].Reason != "ServiceAccountNotOptedIn" || !strings.Contains(st.Conditions[0].Message, want) {
			t.Fatalf("%s: %+v", name, st)
		}
		if e := kubeAPI.events[len(kubeAPI.events)-1]; !strings.HasPrefix(e, "team-a/RollSecret/"+name+" Warning ServiceAccountNotOptedIn: ") || !strings.Contains(e, want) {
			t.Fatalf("%s's events: %q", name, kubeAPI.events)
		}
	}
	notOptedIn("unasked")
	if strings.Join(kubeAPI.tokenRequests, ",") != "team-a/app,team-b/app" {
		t.Fatalf("tokens requested for %v", kubeAPI.tokenRequests)
	}
	if st := kubeAPI.status["team-a/web"]; len(st.Conditions) != 1 || st.Conditions[0].Status != "True" {
		t.Fatalf("a synced RollSecret's condition: %+v", st)
	}
	// Taking the annotation away stops a RollSecret whose login the operator still holds; the
	// failure is one event, not one per pass.
	kubeAPI.mu.Lock()
	kubeAPI.accounts["team-a/app"] = map[string]string{"roll.sh/rollsecrets": "other"}
	kubeAPI.mu.Unlock()
	for range 2 {
		if err := o.pass(context.Background()); err != nil {
			t.Fatal(err)
		}
	}
	notOptedIn("web")
	if n := strings.Count(strings.Join(kubeAPI.events, "\n"), "RollSecret/web "); n != 1 || strings.Count(strings.Join(kubeAPI.tokenRequests, ","), "team-a/app") != 1 || slices.Contains(kubeAPI.tokenRequests, "team-a/deployer") {
		t.Fatalf("%d events for web, tokens requested for %v", n, kubeAPI.tokenRequests)
	}
}

// After the digest moves, a RollSecret's values are read through `…/values/delta`: only the
// changed key comes back, and the Secret holds the whole folder. A full-set answer (here a
// changed basis) is written as it is.
func TestAChangeIsReadThroughADelta(t *testing.T) {
	kubeAPI := &fakeKube{secrets: map[string]*secretObj{}, status: map[string]rollStatus{}}
	var rs rollSecret
	rs.Metadata = meta{Name: "web", Namespace: "apps", UID: "uid-web", Generation: 1}
	rs.Spec.Environment = "production"
	kubeAPI.rs = append(kubeAPI.rs, rs)
	rolld := &fakeRolld{digest: "d1", value: "postgres://db/one", extra: map[string]string{"LOG_LEVEL": "debug"}, delta: true, basis: "b1"}
	k8s, roll := httptest.NewServer(kubeAPI), httptest.NewServer(rolld)
	defer k8s.Close()
	defer roll.Close()
	o := &operator{
		kube: &kube{api: k8s.URL, token: "sa", http: http.DefaultClient}, api: roll.URL, identity: "idn_cluster",
		oidc: func() (string, error) { return "projected-sa-token", nil }, now: time.Now, clients: map[string]*secrets.Client{},
		namespaces: map[string]bool{"apps": true},
	}
	ctx := context.Background()
	check := func(when, want string, fullSets int, sent int) {
		t.Helper()
		if err := o.pass(ctx); err != nil {
			t.Fatal(err)
		}
		s := kubeAPI.secrets["apps/web"]
		if s == nil || len(s.Data) != 2 || string(s.Data["DB_URL"]) != want || string(s.Data["LOG_LEVEL"]) != "debug" {
			t.Fatalf("%s: the Secret %+v, status %+v", when, s, kubeAPI.status["apps/web"])
		}
		rolld.mu.Lock()
		defer rolld.mu.Unlock()
		if rolld.reads != 0 || rolld.fullSets != fullSets || len(rolld.sent) != sent {
			t.Fatalf("%s: %d full reads, %d full sets, sent %v", when, rolld.reads, rolld.fullSets, rolld.sent)
		}
	}
	check("the first pass", "postgres://db/one", 1, 2)

	rolld.mu.Lock()
	rolld.digest, rolld.value = "d2", "postgres://db/two"
	rolld.mu.Unlock()
	check("a one-key change", "postgres://db/two", 1, 1)
	if rolld.sent[0] != "DB_URL" {
		t.Fatalf("sent %v", rolld.sent)
	}

	rolld.mu.Lock()
	rolld.digest, rolld.value, rolld.basis = "d3", "postgres://db/three", "b2"
	rolld.mu.Unlock()
	check("a full-set answer", "postgres://db/three", 2, 2)
}

// Watching a list of namespaces (the chart's watchNamespaces), the operator lists RollSecrets in
// each, so a Role per namespace is all its RBAC needs; a RollSecret elsewhere isn't touched.
func TestAWatchedNamespacesOperatorNeedsOnlyTheirRoles(t *testing.T) {
	kubeAPI := &fakeKube{secrets: map[string]*secretObj{}, status: map[string]rollStatus{}, roles: []string{"team-a", "team-b"}}
	for _, ns := range []string{"team-a", "team-b", "team-c"} {
		var rs rollSecret
		rs.Metadata = meta{Name: "web", Namespace: ns, UID: "uid-" + ns, Generation: 1}
		rs.Spec.Environment = "production"
		kubeAPI.rs = append(kubeAPI.rs, rs)
	}
	rolld := &fakeRolld{digest: "d1", value: "postgres://db/one"}
	k8s, roll := httptest.NewServer(kubeAPI), httptest.NewServer(rolld)
	defer k8s.Close()
	defer roll.Close()
	o := &operator{
		kube: &kube{api: k8s.URL, token: "sa", http: http.DefaultClient}, api: roll.URL, identity: "idn_cluster",
		oidc: func() (string, error) { return "projected-sa-token", nil }, now: time.Now, clients: map[string]*secrets.Client{},
		namespaces: map[string]bool{"*": true}, watch: []string{"team-a", "team-b"},
	}
	if err := o.pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	kubeAPI.mu.Lock()
	defer kubeAPI.mu.Unlock()
	for _, ns := range []string{"team-a", "team-b"} {
		if st := kubeAPI.status[ns+"/web"]; st.Error != "" || kubeAPI.secrets[ns+"/web"] == nil {
			t.Fatalf("%s: status %+v, secret %v", ns, st, kubeAPI.secrets[ns+"/web"])
		}
	}
	if _, ok := kubeAPI.status["team-c/web"]; ok || kubeAPI.secrets["team-c/web"] != nil {
		t.Fatal("a RollSecret outside the watched namespaces was reconciled")
	}
}

// A folder holding a dynamic credential: the operator never has one issued (each read would, and
// its lease would end with the Secret still holding it), and the status and an event name it.
func TestADynamicKeyIsLeftOutAndNamed(t *testing.T) {
	kubeAPI := &fakeKube{secrets: map[string]*secretObj{}, status: map[string]rollStatus{}}
	var rs rollSecret
	rs.Metadata = meta{Name: "web", Namespace: "apps", UID: "uid-web", Generation: 1}
	rs.Spec.Environment = "production"
	kubeAPI.rs = append(kubeAPI.rs, rs)
	rolld := &fakeRolld{digest: "d1", value: "postgres://db/one", delta: true, basis: "b1", dynamic: map[string]string{"AWS_SESSION": "fake-issued-credential"}}
	k8s, roll := httptest.NewServer(kubeAPI), httptest.NewServer(rolld)
	defer k8s.Close()
	defer roll.Close()
	o := &operator{
		kube: &kube{api: k8s.URL, token: "sa", http: http.DefaultClient}, api: roll.URL, identity: "idn_cluster",
		oidc: func() (string, error) { return "projected-sa-token", nil }, now: time.Now, clients: map[string]*secrets.Client{},
		namespaces: map[string]bool{"apps": true},
	}
	if err := o.pass(context.Background()); err != nil {
		t.Fatal(err)
	}
	s, st := kubeAPI.secrets["apps/web"], kubeAPI.status["apps/web"]
	if s == nil || len(s.Data) != 1 || string(s.Data["DB_URL"]) != "postgres://db/one" || rolld.issued != 0 {
		t.Fatalf("the Secret %+v, %d issued", s, rolld.issued)
	}
	if st.DynamicKeys != "AWS_SESSION" || st.Error != "" {
		t.Fatalf("status %+v", st)
	}
	if len(kubeAPI.events) != 1 || !strings.Contains(kubeAPI.events[0], "Warning DynamicKeysLeftOut: not in the Secret: AWS_SESSION (dynamic credentials") {
		t.Fatalf("events %q", kubeAPI.events)
	}
}
