package provider

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"regexp"
	"strings"
	"sync"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/providerserver"
	fwresource "github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/tfsdk"
	"github.com/hashicorp/terraform-plugin-framework/types"
	"github.com/hashicorp/terraform-plugin-go/tfprotov6"
	"github.com/hashicorp/terraform-plugin-testing/helper/resource"
	"github.com/hashicorp/terraform-plugin-testing/plancheck"
	"github.com/hashicorp/terraform-plugin-testing/terraform"
)

// roll apps' API in memory (docs/apps/http-api.md): services, their environments, variables,
// custom domains and links, and the project's notification targets and log drains, with the
// operator's token. A service's run and build settings merge as the API's do: null is the default.
type fakeApps struct {
	mu       sync.Mutex
	next     int
	services map[string]map[string]any
	vars     map[string]map[string]any // svc/env/name → {value, sealed}
	domains  map[string]map[string]any // svc/env/host → Domain
	envs     map[string]map[string]any // svc/env → Environment
	puts     map[string]map[string]any // svc/env → its last PUT's body
	links    map[string]map[string]any // svc/kind/ref → Link
	notify   map[string]map[string]any // id → NotifyTarget (+ url)
	logins   map[string]string         // svc → "user:token"
	drains   map[string]map[string]any // id → LogDrain
	sealed   map[string]map[string]any // drain id → {url, headers}: what's never answered
	page     map[string]any            // the project's status page, or nil
	pulls    map[string]string         // svc → its registry login's password
	first    map[string]string         // svc → the password an image service's first deploy pulled with ("" for none)
	hooks    map[string]string         // svc/env → its deploy hook's token
}

func newFakeApps() *fakeApps {
	return &fakeApps{services: map[string]map[string]any{}, vars: map[string]map[string]any{}, domains: map[string]map[string]any{}, envs: map[string]map[string]any{}, puts: map[string]map[string]any{}, links: map[string]map[string]any{}, notify: map[string]map[string]any{}, logins: map[string]string{}, drains: map[string]map[string]any{}, sealed: map[string]map[string]any{}, pulls: map[string]string{}, first: map[string]string{}, hooks: map[string]string{}}
}

// merge is the API's Patch: a key replaced, or back to its default (gone) when null.
func merge(into, patch map[string]any) {
	for k, v := range patch {
		if v == nil {
			delete(into, k)
		} else {
			into[k] = v
		}
	}
}

// asAnswered takes out of a service's run settings what the API leaves out of its answers: the
// defaults that aren't false or empty (model.rs: `public`, `restart`, `rollout.overlap`).
func asAnswered(run map[string]any) {
	if run["public"] == true {
		delete(run, "public")
	}
	if run["restart"] == "always" {
		delete(run, "restart")
	}
	if rollout, ok := run["rollout"].(map[string]any); ok && rollout["overlap"] == true {
		delete(rollout, "overlap")
	}
}

// drain answers /v1/apps/projects/prj_a/drains[/{id}]: a drain's URL and its headers' values go
// in and never come back.
func (f *fakeApps) drain(parts []string, method string, body map[string]any) (int, any) {
	if len(parts) == 0 && method == http.MethodPost {
		f.next++
		id := fmt.Sprintf("drn_%d", f.next)
		u, _ := url.Parse(fmt.Sprint(body["url"]))
		d := map[string]any{"id": id, "project": "prj_a", "host": u.Host, "format": "ndjson", "headers": []any{}}
		// A search drain: its minutes too, unless it says not.
		if body["search"] != nil {
			d["host"], d["format"], d["metrics"] = "search.example.com", "search", body["metrics"] != false
		}
		for _, k := range []string{"format", "sources", "environments", "services", "previews"} {
			if body[k] != nil {
				d[k] = body[k]
			}
		}
		headers, _ := body["headers"].(map[string]any)
		for k := range headers {
			d["headers"] = append(d["headers"].([]any), k)
		}
		f.drains[id], f.sealed[id] = d, map[string]any{"url": body["url"], "headers": headers}
		out := map[string]any{"secret": "whsec_" + id}
		for k, v := range d {
			out[k] = v
		}
		return 201, out
	}
	if len(parts) == 0 {
		list := []any{}
		for _, d := range f.drains {
			list = append(list, d)
		}
		return 200, list
	}
	d := f.drains[parts[0]]
	if d == nil {
		return 404, map[string]string{"error": "no log drain"}
	}
	switch method {
	case http.MethodDelete:
		delete(f.drains, parts[0])
		delete(f.sealed, parts[0])
		return 204, nil
	case http.MethodPatch:
		for k, v := range body {
			switch k {
			case "headers":
				f.sealed[parts[0]]["headers"] = v
			case "sources", "environments", "services", "previews", "metrics":
				d[k] = v
			default:
				return 400, map[string]string{"error": k + " can't be changed (a new URL or format is a new drain)"}
			}
		}
	}
	return 200, d
}

// project answers /v1/apps/projects/prj_a/…: its services and notification targets.
func (f *fakeApps) project(parts []string, method string, body map[string]any) (int, any) {
	if len(parts) < 2 || parts[0] != "prj_a" {
		return 404, map[string]string{"error": "no project"}
	}
	if parts[1] == "drains" {
		return f.drain(parts[2:], method, body)
	}
	if parts[1] == "status-page" {
		switch {
		case method == http.MethodPut:
			if f.page == nil {
				f.page = map[string]any{"url": "https://status-k3x9.up.roll.site"}
			}
			f.page["title"], f.page["items"] = body["title"], body["items"]
			// The environment is answered whether or not it was sent.
			for _, it := range f.page["items"].([]any) {
				if it := it.(map[string]any); it["environment"] == nil || it["environment"] == "" {
					it["environment"] = "production"
				}
			}
		case f.page == nil:
			return 404, map[string]string{"error": "prj_a has no status page"}
		case method == http.MethodDelete:
			f.page = nil
			return 204, nil
		}
		return 200, f.page
	}
	if parts[1] == "services" {
		list := []any{}
		for _, s := range f.services {
			list = append(list, s)
		}
		return 200, list
	}
	if len(parts) == 2 && method == http.MethodPost {
		f.next++
		id := fmt.Sprintf("ntf_%d", f.next)
		n := map[string]any{"id": id, "project": "prj_a", "kind": body["kind"], "host": "hooks.example.com", "events": []any{"deploy.failed", "crash_loop"}, "environments": []any{}, "services": []any{}, "previews": body["previews"], "url": body["url"]}
		for _, k := range []string{"events", "environments", "services"} {
			if body[k] != nil {
				n[k] = body[k]
			}
		}
		f.notify[id] = n
		out := map[string]any{"secret": "whsec_1"}
		for k, v := range n {
			if k != "url" {
				out[k] = v
			}
		}
		return 201, out
	}
	if len(parts) == 2 {
		list := []any{}
		for _, n := range f.notify {
			out := map[string]any{}
			for k, v := range n {
				if k != "url" {
					out[k] = v
				}
			}
			list = append(list, out)
		}
		return 200, list
	}
	n := f.notify[parts[2]]
	if n == nil {
		return 404, map[string]string{"error": "no target"}
	}
	switch method {
	case http.MethodDelete:
		delete(f.notify, parts[2])
		return 204, nil
	case http.MethodPatch:
		defaults := map[string]any{"events": []any{"deploy.failed", "crash_loop"}, "environments": []any{}, "services": []any{}}
		for k, v := range body {
			if v == nil {
				v = defaults[k]
			}
			n[k] = v
		}
	}
	return 200, n
}

func (f *fakeApps) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	f.mu.Lock()
	defer f.mu.Unlock()
	write := func(code int, v any) {
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(code)
		if v != nil {
			_ = json.NewEncoder(w).Encode(v)
		}
	}
	if r.Header.Get("Authorization") != "Bearer rlt_terraform" {
		write(401, map[string]string{"error": "no token"})
		return
	}
	var body map[string]any
	_ = json.NewDecoder(r.Body).Decode(&body)
	if p, ok := strings.CutPrefix(r.URL.Path, "/v1/apps/projects/"); ok {
		code, v := f.project(strings.Split(p, "/"), r.Method, body)
		write(code, v)
		return
	}
	rest := strings.TrimPrefix(r.URL.Path, "/v1/apps/services")
	parts := strings.Split(strings.Trim(rest, "/"), "/")
	if rest == "" && r.Method == http.MethodPost {
		f.next++
		id := fmt.Sprintf("svc_%012d", f.next)
		// roll's defaults, which the answer always carries.
		run := map[string]any{"type": "web", "min_instances": 0, "max_instances": 3, "memory_mb": 512, "cpu": 0.5, "concurrency": 50, "health_timeout_s": 60}
		merge(run, body["run"].(map[string]any))
		asAnswered(run)
		build := map[string]any{"builder": "auto"}
		if b, ok := body["build"].(map[string]any); ok {
			merge(build, b)
		}
		s := map[string]any{"id": id, "project": body["project"], "name": body["name"], "source": body["source"], "run": run, "build": build, "environments": []any{map[string]any{"name": "production", "url": fmt.Sprintf("https://%s.up.roll.site", body["name"])}}}
		f.services[id] = s
		if l, ok := body["git_login"].(map[string]any); ok {
			f.logins[id] = fmt.Sprintf("%s:%s", l["username"], l["password"])
			s["git_login"] = map[string]any{"host": "gitlab.example.com", "username": l["username"]}
		}
		// An image's first deploy starts here: it pulls with the login the create carried.
		if body["source"].(map[string]any)["kind"] == "image" {
			f.first[id] = ""
			if l, ok := body["registry"].(map[string]any); ok {
				f.pulls[id], f.first[id] = fmt.Sprint(l["password"]), fmt.Sprint(l["password"])
				s["registry"] = map[string]any{"server": "ghcr.io", "username": l["username"]}
			}
		}
		write(201, s)
		return
	}
	s := f.services[parts[0]]
	if s == nil {
		write(404, map[string]string{"error": "no service " + parts[0]})
		return
	}
	if len(parts) == 1 {
		switch r.Method {
		case http.MethodPatch:
			s["name"], s["source"] = body["name"], body["source"]
			merge(s["run"].(map[string]any), body["run"].(map[string]any))
			asAnswered(s["run"].(map[string]any))
			if b, ok := body["build"].(map[string]any); ok {
				merge(s["build"].(map[string]any), b)
			}
		case http.MethodDelete:
			delete(f.services, parts[0])
			delete(f.logins, parts[0])
			delete(f.pulls, parts[0])
			for id := range f.hooks {
				if strings.HasPrefix(id, parts[0]+"/") {
					delete(f.hooks, id)
				}
			}
			// Production goes with its service.
			delete(f.envs, parts[0]+"/production")
			delete(f.puts, parts[0]+"/production")
			write(204, nil)
			return
		}
		write(200, s)
		return
	}
	if parts[1] == "registry" {
		if r.Method == http.MethodDelete {
			delete(f.pulls, parts[0])
			s["registry"] = nil
		} else {
			f.pulls[parts[0]] = fmt.Sprint(body["password"])
			s["registry"] = map[string]any{"server": "ghcr.io", "username": body["username"]}
			if body["server"] != nil {
				s["registry"].(map[string]any)["server"] = body["server"]
			}
		}
		write(200, s)
		return
	}
	// …/environments/{env}/hook: the token's in the answer once.
	if len(parts) == 4 && parts[1] == "environments" && parts[3] == "hook" {
		id := parts[0] + "/" + parts[2]
		if r.Method == http.MethodDelete {
			delete(f.hooks, id)
			write(204, nil)
			return
		}
		f.next++
		f.hooks[id] = fmt.Sprintf("rlk_hook%d", f.next)
		write(201, map[string]any{"path": "/v1/apps/hooks/" + id + "/" + f.hooks[id]})
		return
	}
	if parts[1] == "git-login" {
		if r.Method == http.MethodDelete {
			delete(f.logins, parts[0])
			s["git_login"] = nil
		} else {
			f.logins[parts[0]] = fmt.Sprintf("%s:%s", body["username"], body["password"])
			s["git_login"] = map[string]any{"host": "gitlab.example.com", "username": body["username"]}
		}
		write(200, s)
		return
	}
	if parts[1] == "links" {
		if len(parts) == 2 {
			list := []any{}
			for id, l := range f.links {
				if strings.HasPrefix(id, parts[0]+"/") {
					list = append(list, l)
				}
			}
			write(200, list)
			return
		}
		if len(parts) != 4 {
			write(404, map[string]string{"error": "no route"})
			return
		}
		id := parts[0] + "/" + parts[2] + "/" + parts[3]
		if r.Method == http.MethodDelete {
			delete(f.links, id)
			write(204, nil)
			return
		}
		prefix, _ := body["prefix"].(string)
		if prefix == "" {
			prefix = "ORDERS"
		}
		l := map[string]any{"kind": parts[2], "ref": parts[3], "prefix": prefix, "vars": []any{prefix + "_DATABASE_URL"}}
		f.links[id] = l
		write(200, l)
		return
	}
	// …/environments/{env}: another environment.
	if len(parts) == 3 && parts[1] == "environments" {
		id := parts[0] + "/" + parts[2]
		switch r.Method {
		case http.MethodPut:
			e := f.envs[id]
			if e == nil {
				e = map[string]any{"name": parts[2], "url": fmt.Sprintf("https://%s-%s.up.roll.site", s["name"], parts[2]), "wait_for_ci": false, "branch": nil}
				f.envs[id] = e
			}
			for k, v := range body {
				e[k] = v
			}
			f.puts[id] = body
		case http.MethodDelete:
			delete(f.envs, id)
			delete(f.puts, id)
			write(204, nil)
			return
		}
		e := f.envs[id]
		if e == nil && parts[2] == "production" {
			e = map[string]any{"name": "production", "url": fmt.Sprintf("https://%s.up.roll.site", s["name"])}
		}
		if e == nil {
			write(404, map[string]string{"error": "no environment"})
			return
		}
		out := map[string]any{"hook": f.hooks[id] != ""}
		for k, v := range e {
			out[k] = v
		}
		write(200, out)
		return
	}
	// …/environments/{env}/variables | /domains[/host]
	if len(parts) < 4 || parts[1] != "environments" {
		write(404, map[string]string{"error": "no route"})
		return
	}
	base := parts[0] + "/" + parts[2] + "/"
	switch parts[3] {
	case "variables":
		if r.Method == http.MethodPatch {
			set, _ := body["set"].(map[string]any)
			for k, v := range set {
				sealed := f.vars[base+k] != nil && f.vars[base+k]["sealed"] == true
				f.vars[base+k] = map[string]any{"value": v, "sealed": sealed}
			}
			for _, k := range asList(body["seal"]) {
				f.vars[base+k]["sealed"] = true
			}
			for _, k := range asList(body["unset"]) {
				delete(f.vars, base+k)
			}
		}
		list := []any{}
		for id, v := range f.vars {
			if name, ok := strings.CutPrefix(id, base); ok {
				list = append(list, map[string]any{"name": name, "masked": "••••", "source": "service", "sealed": v["sealed"]})
			}
		}
		write(200, map[string]any{"vars": list})
	case "domains":
		if len(parts) == 5 && r.Method == http.MethodDelete {
			delete(f.domains, base+parts[4])
			write(204, nil)
			return
		}
		if r.Method == http.MethodPost {
			d := map[string]any{"hostname": body["hostname"], "status": "pending", "target": "edge.up.roll.site"}
			f.domains[base+body["hostname"].(string)] = d
			write(201, d)
			return
		}
		list := []any{}
		for id, d := range f.domains {
			if strings.HasPrefix(id, base) {
				list = append(list, d)
			}
		}
		write(200, list)
	}
}

func asList(v any) []string {
	out := []string{}
	for _, x := range func() []any { l, _ := v.([]any); return l }() {
		out = append(out, x.(string))
	}
	return out
}

// The private Git service, environments, log drain, link, notification target and data source
// each step adds: the Git token, the branch, the drain's URL and filter line, the link's prefix
// line, the target's filter line, and how the data source names the service. Staging's password
// and the drain's URL and header are write-only.
const more = `
resource "roll_app_service" "site" {
  name         = "site"
  git_url      = "https://gitlab.example.com/acme/site"
  git_username = "deploy"
  git_token    = %q
}
resource "roll_app_environment" "staging" {
  service = roll_app_service.web.id
  name    = "staging"
  branch  = %q
  settings = jsonencode({ rate_limit = { per_minute = 600 }, traces = true, access = { signed_in = true } })
  access_password_wo         = "staging's password"
  access_password_wo_version = 1
}
resource "roll_app_environment" "production" {
  service  = roll_app_service.web.id
  name     = "production"
  settings = jsonencode({ allow_ips = ["203.0.113.0/24"] })
}
resource "roll_app_log_drain" "logs" {
  url_wo             = %q
  url_wo_version     = 1
  format             = "otlp"
  headers_wo         = { authorization = "Bearer k1" }
  headers_wo_version = 1
  services           = [roll_app_service.web.id]
  %s
}
resource "roll_app_log_drain" "search" {
  search = "sc_logs"
  %s
}
resource "roll_app_link" "orders" {
  service = roll_app_service.web.id
  kind    = "postgres"
  ref     = "orders"
  %s
}
resource "roll_app_notification" "hook" {
  url = "https://hooks.example.com/roll"
  %s
}
data "roll_app_service" "web" {
  %s
  depends_on = [roll_app_service.web]
}
`

// loginIs checks the Git login the fake keeps for the service named `name`.
func loginIs(f *fakeApps, name, want string) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	for id, s := range f.services {
		if s["name"] == name && f.logins[id] == want {
			return nil
		}
	}
	return fmt.Errorf("%s's login isn't %s: %v", name, want, f.logins)
}

func idOf(name string) resource.ImportStateIdFunc {
	return func(s *terraform.State) (string, error) {
		return s.RootModule().Resources[name].Primary.Attributes["id"], nil
	}
}

// notInState checks that no resource's state holds any of `secrets`.
func notInState(secrets ...string) resource.TestCheckFunc {
	return func(s *terraform.State) error {
		for name, r := range s.RootModule().Resources {
			for k, v := range r.Primary.Attributes {
				for _, secret := range secrets {
					if strings.Contains(v, secret) {
						return fmt.Errorf("%s.%s holds %q", name, k, secret)
					}
				}
			}
		}
		return nil
	}
}

func TestAppsAsCode(t *testing.T) {
	t.Parallel()
	f := newFakeApps()
	srv := httptest.NewServer(f)
	defer srv.Close()
	// web's run and build settings, as jsonencode writes them, and the same run settings by hand:
	// other key order, other spacing, 15 as 15.0. The last three are roll's defaults, which the
	// API leaves out of its answers: naming them plans nothing either.
	const encoded = `
  run = jsonencode({
    health_path    = "/healthz"
    health_every_s = 15
    pre_deploy     = "bin/migrate"
    schedules      = [{ name = "sweep", schedule = "0 * * * *", command = "bin/sweep" }]
    public         = true
    restart        = "always"
    rollout        = { overlap = true }
  })
  build = jsonencode({ watch = ["web/**"], timeout_s = 900 })`
	const byHand = `
  run = <<-JSON
    { "schedules": [ { "command": "bin/sweep", "schedule": "0 * * * *", "name": "sweep" } ],
      "pre_deploy": "bin/migrate",   "health_every_s": 15.0, "health_path": "/healthz",
      "rollout": { "overlap": true }, "restart": "always", "public": true }
  JSON
  build = "{\"timeout_s\":900,\"watch\":[\"web/**\"]}"`
	provider := fmt.Sprintf(`
provider "roll" {
  api_url = %q
  token   = "rlt_terraform"
  project = "prj_a"
}`, srv.URL)
	drainWO := func(url string) string {
		return fmt.Sprintf(`
resource "roll_app_log_drain" "plain" {
  url_wo         = %q
  url_wo_version = 1
}`, url)
	}
	config := func(max int, level string, run string, more string) string {
		return fmt.Sprintf(`%s
resource "roll_app_service" "web" {
  name          = "web"
  image         = "nginx:1.27"
  port          = 80
  max_instances = %d
  %s
}
resource "roll_app_service" "nightly" {
  name     = "nightly"
  image    = "acme/jobs:1"
  type     = "cron"
  schedule = "0 3 * * *"
}
resource "roll_app_variable" "level" {
  service = roll_app_service.web.id
  name    = "LOG_LEVEL"
  value   = %q
}
resource "roll_app_variable" "key" {
  service = roll_app_service.web.id
  name    = "API_KEY"
  value   = "sk_live_1"
  sealed  = true
}
resource "roll_app_domain" "www" {
  service  = roll_app_service.web.id
  hostname = "www.example.com"
}
%s
`, provider, max, run, level, more)
	}
	// setting reads a service's run or build setting as the fake holds it (nil: unset).
	setting := func(service, part, key string) any {
		f.mu.Lock()
		defer f.mu.Unlock()
		for _, s := range f.services {
			if s["name"] == service {
				return s[part].(map[string]any)[key]
			}
		}
		return nil
	}
	settingIs := func(service, part, key string, want any) resource.TestCheckFunc {
		return func(*terraform.State) error {
			if got := setting(service, part, key); fmt.Sprint(got) != fmt.Sprint(want) {
				return fmt.Errorf("%s's %s.%s is %v, not %v", service, part, key, got, want)
			}
			return nil
		}
	}
	envSetting := func(env, key string) any {
		f.mu.Lock()
		defer f.mu.Unlock()
		for id, e := range f.envs {
			if strings.HasSuffix(id, "/"+env) {
				return e[key]
			}
		}
		return nil
	}
	var drain string // the drain's id, as the first step made it
	const drainURL = "https://logs.example.com/v1/logs?token=tok_drain"
	first := config(2, "info", encoded, fmt.Sprintf(more, "glpat-1", "main", drainURL, `sources = ["runtime", "http"]`, `metrics = false`, `prefix = "ORDERS"`, `events = ["deploy.failed"]`, "id = roll_app_service.web.id"))
	changed := func(drainURL string) string {
		return config(3, "debug", `run = jsonencode({ health_path = "/healthz", health_every_s = 30 })`, fmt.Sprintf(more, "glpat-2", "develop", drainURL, `environments = ["production"]`, `metrics = true`, `prefix = "SHOP"`, `environments = ["production"]`, `name = "web"`))
	}
	unchanged := resource.ConfigPlanChecks{PreApply: []plancheck.PlanCheck{plancheck.ExpectEmptyPlan()}}
	value := func(k string) any {
		f.mu.Lock()
		defer f.mu.Unlock()
		for id, v := range f.vars {
			if strings.HasSuffix(id, "/production/"+k) {
				return v["value"]
			}
		}
		return nil
	}
	resource.UnitTest(t, resource.TestCase{
		ProtoV6ProviderFactories: map[string]func() (tfprotov6.ProviderServer, error){"roll": providerserver.NewProtocol6WithError(New("test")())},
		Steps: []resource.TestStep{
			// A password in `settings` would be in the plan and the state: it has a write-only attribute.
			{
				Config: provider + `
resource "roll_app_environment" "open" {
  service  = "svc_a"
  name     = "staging"
  settings = jsonencode({ access = { password = "in the plan" } })
}`,
				ExpectError: regexp.MustCompile(`access\.password has an attribute`),
			},
			{
				Config: first,
				Check: resource.ComposeAggregateTestCheckFunc(
					// A whole service: its health check, pre-deploy command, a command on a schedule and its build.
					settingIs("web", "run", "health_path", "/healthz"),
					settingIs("web", "run", "pre_deploy", "bin/migrate"),
					settingIs("web", "run", "schedules", []any{map[string]any{"name": "sweep", "schedule": "0 * * * *", "command": "bin/sweep"}}),
					settingIs("web", "build", "timeout_s", 900),
					settingIs("nightly", "run", "schedule", "0 3 * * *"),
					resource.TestCheckResourceAttr("roll_app_service.nightly", "schedule", "0 3 * * *"),
					// Each environment's settings, production's too, went with its PUT, and staging's
					// write-only password in its `access`.
					func(*terraform.State) error {
						if got := fmt.Sprint(envSetting("staging", "rate_limit"), envSetting("production", "allow_ips"), envSetting("staging", "access")); got != "map[per_minute:600] [203.0.113.0/24] map[password:staging's password signed_in:true]" {
							return fmt.Errorf("the environments' settings: %s", got)
						}
						return nil
					},
					// Taking production over says nothing about waiting for CI: the file doesn't.
					func(*terraform.State) error {
						f.mu.Lock()
						defer f.mu.Unlock()
						for id, body := range f.puts {
							if _, sent := body["wait_for_ci"]; sent || len(f.puts) != 2 {
								return fmt.Errorf("%s's PUT: %v (of %d)", id, body, len(f.puts))
							}
						}
						return nil
					},
					// What's write-only is in no resource's state.
					notInState("staging's password", "tok_drain", "Bearer k1"),
					// The drain: its URL and header went in, and only its host comes back.
					resource.TestCheckResourceAttr("roll_app_log_drain.logs", "host", "logs.example.com"),
					resource.TestCheckResourceAttr("roll_app_log_drain.logs", "sources.#", "2"),
					// A search drain's minutes are left out when the file says so.
					resource.TestCheckResourceAttr("roll_app_log_drain.search", "metrics", "false"),
					func(s *terraform.State) error {
						a := s.RootModule().Resources["roll_app_log_drain.logs"].Primary.Attributes
						drain = a["id"]
						f.mu.Lock()
						defer f.mu.Unlock()
						if got := fmt.Sprint(f.sealed[drain]); got != "map[headers:map[authorization:Bearer k1] url:"+drainURL+"]" || a["secret"] != "whsec_"+drain {
							return fmt.Errorf("the drain: %s, secret %s", got, a["secret"])
						}
						return nil
					},
					resource.TestCheckResourceAttr("roll_app_service.web", "url", "https://web.up.roll.site"),
					resource.TestCheckResourceAttr("roll_app_service.web", "max_instances", "2"),
					resource.TestCheckResourceAttr("roll_app_service.web", "type", "web"),
					resource.TestCheckResourceAttr("roll_app_variable.key", "sealed", "true"),
					resource.TestCheckResourceAttr("roll_app_domain.www", "target", "edge.up.roll.site"),
					resource.TestCheckResourceAttr("roll_app_environment.staging", "url", "https://web-staging.up.roll.site"),
					resource.TestCheckResourceAttr("roll_app_environment.staging", "branch", "main"),
					func(*terraform.State) error { return loginIs(f, "site", "deploy:glpat-1") },
					resource.TestCheckResourceAttr("roll_app_link.orders", "vars.0", "ORDERS_DATABASE_URL"),
					resource.TestCheckResourceAttr("roll_app_notification.hook", "secret", "whsec_1"),
					resource.TestCheckResourceAttr("roll_app_notification.hook", "events.#", "1"),
					resource.TestCheckResourceAttr("data.roll_app_service.web", "environments.production", "https://web.up.roll.site"),
					func(*terraform.State) error {
						if value("LOG_LEVEL") != "info" || value("API_KEY") != "sk_live_1" {
							return fmt.Errorf("the variables: %v", f.vars)
						}
						return nil
					},
				),
			},
			// The same settings written another way plan nothing, and neither do roll's defaults for
			// the settings the configuration doesn't name (cpu, concurrency, the builder).
			{Config: config(2, "info", byHand, fmt.Sprintf(more, "glpat-1", "main", drainURL, `sources = ["runtime", "http"]`, `metrics = false`, `prefix = "ORDERS"`, `events = ["deploy.failed"]`, "id = roll_app_service.web.id")), ConfigPlanChecks: unchanged},
			{
				// A setting the configuration names, changed elsewhere, is put back; one it doesn't name is left.
				PreConfig: func() {
					f.mu.Lock()
					defer f.mu.Unlock()
					for _, s := range f.services {
						if s["name"] == "web" {
							merge(s["run"].(map[string]any), map[string]any{"health_path": "/elsewhere", "cpu": 2.0})
						}
					}
				},
				Config:           first,
				ConfigPlanChecks: resource.ConfigPlanChecks{PreApply: []plancheck.PlanCheck{plancheck.ExpectResourceAction("roll_app_service.web", plancheck.ResourceActionUpdate)}},
				Check:            resource.ComposeAggregateTestCheckFunc(settingIs("web", "run", "health_path", "/healthz"), settingIs("web", "run", "cpu", 2)),
			},
			{
				// Staging's access changed by hand (its password taken off): the state can't show it.
				PreConfig: func() {
					f.mu.Lock()
					defer f.mu.Unlock()
					for id, e := range f.envs {
						if strings.HasSuffix(id, "/staging") {
							e["access"] = map[string]any{"signed_in": false}
						}
					}
				},
				// Changed in place: the service's size and run settings (a key taken out is its default again, and so is its whole build), the variable's value, the environment's branch, the drain's filters, the link's prefix and the target's filters (their secrets stay).
				Config: changed(drainURL),
				Check: resource.ComposeAggregateTestCheckFunc(
					settingIs("web", "run", "health_every_s", 30),
					settingIs("web", "run", "pre_deploy", nil),
					settingIs("web", "run", "schedules", nil),
					settingIs("web", "build", "watch", nil),
					settingIs("web", "build", "builder", "auto"),
					resource.TestCheckResourceAttr("roll_app_log_drain.logs", "sources.0", "runtime"),
					resource.TestCheckResourceAttr("roll_app_log_drain.logs", "sources.#", "1"),
					resource.TestCheckResourceAttr("roll_app_log_drain.logs", "environments.0", "production"),
					// A search drain's metrics change in place.
					resource.TestCheckResourceAttr("roll_app_log_drain.search", "metrics", "true"),
					func(s *terraform.State) error {
						f.mu.Lock()
						defer f.mu.Unlock()
						if d := f.drains[s.RootModule().Resources["roll_app_log_drain.search"].Primary.Attributes["id"]]; d == nil || d["metrics"] != true {
							return fmt.Errorf("the search drain was made again, or kept its metrics off: %v", d)
						}
						return nil
					},
					func(s *terraform.State) error {
						if a := s.RootModule().Resources["roll_app_log_drain.logs"].Primary.Attributes; a["id"] != drain || a["secret"] != "whsec_"+drain {
							return fmt.Errorf("the drain was made again: %s, not %s", a["id"], drain)
						}
						return nil
					},
					resource.TestCheckResourceAttr("roll_app_service.web", "max_instances", "3"),
					resource.TestCheckResourceAttr("roll_app_environment.staging", "branch", "develop"),
					// Only its branch changed, and its `access` went again whole, so the hand's change
					// is put back (the same password keeps its hash: its visitors stay signed in).
					func(*terraform.State) error {
						f.mu.Lock()
						defer f.mu.Unlock()
						for id, body := range f.puts {
							if strings.HasSuffix(id, "/staging") && (fmt.Sprint(body["access"]) != "map[password:staging's password signed_in:true]" || body["branch"] != "develop") {
								return fmt.Errorf("staging's PUT: %v", body)
							}
						}
						return nil
					},
					func(*terraform.State) error { return loginIs(f, "site", "deploy:glpat-2") },
					resource.TestCheckResourceAttr("roll_app_link.orders", "vars.0", "SHOP_DATABASE_URL"),
					resource.TestCheckResourceAttr("roll_app_notification.hook", "environments.0", "production"),
					resource.TestCheckResourceAttr("roll_app_notification.hook", "events.#", "2"),
					resource.TestCheckResourceAttr("roll_app_notification.hook", "secret", "whsec_1"),
					resource.TestCheckResourceAttrPair("data.roll_app_service.web", "id", "roll_app_service.web", "id"),
					func(*terraform.State) error {
						if value("LOG_LEVEL") != "debug" {
							return fmt.Errorf("LOG_LEVEL is %v", value("LOG_LEVEL"))
						}
						return nil
					},
				),
			},
			// A write-only URL on another host than the drain's is another drain, though nothing
			// in the state changes.
			{
				Config:             changed("https://elsewhere.example.com/v1/logs?token=tok_drain"),
				PlanOnly:           true,
				ExpectNonEmptyPlan: true,
				ConfigPlanChecks:   resource.ConfigPlanChecks{PostApplyPreRefresh: []plancheck.PlanCheck{plancheck.ExpectResourceAction("roll_app_log_drain.logs", plancheck.ResourceActionReplace)}},
			},
			// A service's run and build come in unset (nothing says which keys are the configuration's).
			{ResourceName: "roll_app_service.web", ImportState: true, ImportStateVerify: true, ImportStateVerifyIgnore: []string{"run", "build"}},
			{ResourceName: "roll_app_log_drain.logs", ImportState: true, ImportStateVerify: true, ImportStateVerifyIgnore: []string{"url_wo_version", "headers_wo_version", "secret"}, ImportStateIdFunc: func(s *terraform.State) (string, error) {
				a := s.RootModule().Resources["roll_app_log_drain.logs"].Primary.Attributes
				return a["project"] + "/" + a["id"], nil
			}},
			{ResourceName: "roll_app_environment.staging", ImportState: true, ImportStateVerify: true, ImportStateVerifyIgnore: []string{"variables_from", "settings", "access_password_wo_version"}, ImportStateIdFunc: idOf("roll_app_environment.staging")},
			{ResourceName: "roll_app_link.orders", ImportState: true, ImportStateVerify: true, ImportStateIdFunc: idOf("roll_app_link.orders")},
			{ResourceName: "roll_app_notification.hook", ImportState: true, ImportStateVerify: true, ImportStateVerifyIgnore: []string{"url", "secret"}, ImportStateIdFunc: func(s *terraform.State) (string, error) {
				a := s.RootModule().Resources["roll_app_notification.hook"].Primary.Attributes
				return a["project"] + "/" + a["id"], nil
			}},
			{
				ResourceName:      "roll_app_domain.www",
				ImportState:       true,
				ImportStateVerify: true,
				ImportStateIdFunc: func(s *terraform.State) (string, error) {
					return s.RootModule().Resources["roll_app_domain.www"].Primary.Attributes["id"], nil
				},
			},
			// A drain moved from url to url_wo: the same URL stays the drain it is, and another one
			// on the same host (a token added) is another drain, not the old URL kept silently.
			{Config: provider + `
resource "roll_app_log_drain" "plain" {
  url = "https://logs.example.com/in"
}`},
			{
				Config:             provider + drainWO("https://logs.example.com/in"),
				PlanOnly:           true,
				ExpectNonEmptyPlan: true,
				ConfigPlanChecks:   resource.ConfigPlanChecks{PostApplyPreRefresh: []plancheck.PlanCheck{plancheck.ExpectResourceAction("roll_app_log_drain.plain", plancheck.ResourceActionUpdate)}},
			},
			{
				Config:             provider + drainWO("https://logs.example.com/in?token=tok_new"),
				PlanOnly:           true,
				ExpectNonEmptyPlan: true,
				ConfigPlanChecks:   resource.ConfigPlanChecks{PostApplyPreRefresh: []plancheck.PlanCheck{plancheck.ExpectResourceAction("roll_app_log_drain.plain", plancheck.ResourceActionReplace)}},
			},
		},
		CheckDestroy: func(*terraform.State) error {
			f.mu.Lock()
			defer f.mu.Unlock()
			if len(f.services)+len(f.vars)+len(f.domains)+len(f.envs)+len(f.links)+len(f.notify)+len(f.logins)+len(f.drains) != 0 {
				return fmt.Errorf("left behind: %v %v %v %v %v %v %v", f.services, f.vars, f.domains, f.envs, f.links, f.notify, f.drains)
			}
			return nil
		},
	})
}

// A drain's state from before headers_wo: its headers leave it, and so does a URL with a login in
// it; the rest (its id, its signing secret) stays.
func TestAppLogDrainStateUpgrade(t *testing.T) {
	t.Parallel()
	ctx := context.Background()
	r := &appLogDrainResource{}
	upgrade := r.UpgradeState(ctx)[0]
	var now fwresource.SchemaResponse
	r.Schema(ctx, fwresource.SchemaRequest{}, &now)
	none := types.ListValueMust(types.StringType, []attr.Value{})
	for url, kept := range map[string]bool{"https://user:pw@logs.example.com/in": false, "https://logs.example.com/in": true} {
		old := tfsdk.State{Schema: *upgrade.PriorSchema}
		d := old.Set(ctx, appLogDrainV0{ID: types.StringValue("drn_1"), Project: types.StringValue("prj_a"), URL: types.StringValue(url), Format: types.StringValue("ndjson"),
			Headers: types.MapValueMust(types.StringType, map[string]attr.Value{"authorization": types.StringValue("Bearer k1")}),
			Sources: none, Environments: none, Services: none, Previews: types.BoolValue(false), Host: types.StringValue("logs.example.com"), Stream: types.StringValue(""), Secret: types.StringValue("whsec_1")})
		resp := fwresource.UpgradeStateResponse{State: tfsdk.State{Schema: now.Schema}}
		upgrade.StateUpgrader(ctx, fwresource.UpgradeStateRequest{State: &old}, &resp)
		var m appLogDrainModel
		d.Append(resp.Diagnostics...)
		d.Append(resp.State.Get(ctx, &m)...)
		if d.HasError() {
			t.Fatalf("%s: %v", url, d)
		}
		if m.URL.IsNull() == kept || m.ID.ValueString() != "drn_1" || m.Secret.ValueString() != "whsec_1" || m.Host.ValueString() != "logs.example.com" || !m.HeadersWOVersion.IsNull() {
			t.Fatalf("%s: upgraded to %+v", url, m)
		}
		if strings.Contains(fmt.Sprint(resp.State.Raw), "Bearer k1") {
			t.Fatalf("%s: the headers are still in the state: %v", url, resp.State.Raw)
		}
	}
}
