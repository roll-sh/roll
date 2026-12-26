package provider

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/providerserver"
	"github.com/hashicorp/terraform-plugin-go/tfprotov6"
	"github.com/hashicorp/terraform-plugin-testing/helper/resource"
	"github.com/hashicorp/terraform-plugin-testing/plancheck"
	"github.com/hashicorp/terraform-plugin-testing/terraform"
)

// roll previews' project routes in memory (docs/previews.md, "HTTP API"): the rules, merged as
// `Settings::patched` merges them and answered with the sign-ins' own values as ***; the bypass
// secret; deploy hooks.
type fakePreviews struct {
	mu       sync.Mutex
	settings map[string]any
	bypass   string // the live secret
	at       int64
	hooks    map[string]map[string]any // id → hook (+ "token")
	next     int
}

func newFakePreviews() *fakePreviews {
	return &fakePreviews{hooks: map[string]map[string]any{}, settings: map[string]any{
		"enabled": false, "branches": []any{"*"}, "drafts": false, "manual": false, "paths": []any{}, "ignore_paths": []any{}, "skip_authors": []any{},
		"resources": map[string]any{}, "data": "branch", "reset_every_hours": 0, "sleep_after_s": 600, "ttl_hours": 168, "max_previews": 10, "max_bytes": 10 << 30,
		"max_usd_month": 0.0, "secrets": map[string]any{"base": "development", "allow_production": false}, "env": map[string]any{}, "env_for": map[string]any{},
		"github": map[string]any{"comment": true, "status": true, "deployment": true}, "checks": map[string]any{"screenshot": false, "baseline": true, "pages": []any{}, "hide": []any{}},
		"access": "link", "visual_review": "off", "regressions": "off", "browser_checks": "report", "notes": "off", "mail": "catch", "traces": false, "egress": "open",
		"egress_forks": "roll", "data_forks": "schema", "feedback": true, "note_mail": true, "warm": true, "crons": false, "seed": nil, "release": nil,
		"rehearse_when_queued": false, "replay_auto": true, "replay_writes": false, "release_checks": "off", "teardown": nil, "masking": map[string]any{},
	}}
}

// patchRules is Settings::patched's merge: objects merge, but for the maps a patch replaces whole.
func patchRules(into, p map[string]any) {
	for k, v := range p {
		o, isObj := v.(map[string]any)
		slot, ok := into[k].(map[string]any)
		switch k {
		case "resources", "env", "env_for", "masking", "replay_login":
			isObj = false
		}
		if isObj && ok {
			patchRules(slot, o)
		} else {
			into[k] = v
		}
	}
}

// answered is the rules as GET answers them: sealed values as ***, nothing omitted that's set.
func (f *fakePreviews) answered() map[string]any {
	b, _ := json.Marshal(f.settings)
	var out map[string]any
	_ = json.Unmarshal(b, &out)
	if out["replay_login"] == nil {
		delete(out, "replay_login")
	} else {
		out["replay_login"] = maskedReplay(out["replay_login"])
	}
	if hosts, _ := out["egress_hosts"].([]any); len(hosts) == 0 {
		delete(out, "egress_hosts")
	}
	checks := out["checks"].(map[string]any)
	if checks["login"] == nil {
		delete(checks, "login")
	} else {
		checks["login"] = maskedLogin(checks["login"])
	}
	return out
}

func (f *fakePreviews) ServeHTTP(w http.ResponseWriter, r *http.Request) {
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
	rest, ok := strings.CutPrefix(r.URL.Path, "/v1/previews/projects/prj_a/")
	if !ok {
		write(404, map[string]string{"error": "no such project"})
		return
	}
	var body map[string]any
	_ = json.NewDecoder(r.Body).Decode(&body)
	switch route := r.Method + " " + rest; {
	case route == "GET settings":
		write(200, f.answered())
	case route == "PUT settings":
		if strings.Contains(fmt.Sprint(body["replay_login"]), masked) {
			write(400, map[string]string{"error": "replay_login: *** is how a value is answered, never the value"})
			return
		}
		// The check rules' old names under github are checks's, as roll reads them.
		patchRules(f.settings, upgradeChecks(body))
		write(200, f.answered())
	case route == "GET bypass":
		write(200, map[string]any{"enabled": f.bypass != "", "created_at": map[bool]any{true: f.at, false: nil}[f.bypass != ""], "made_by": "operator", "header": "x-roll-preview-bypass"})
	case route == "POST bypass":
		f.next++
		f.bypass, f.at = fmt.Sprintf("fake-bypass-%d", f.next), int64(1_700_000_000_000+f.next)
		write(201, map[string]any{"enabled": true, "created_at": f.at, "made_by": "operator", "header": "x-roll-preview-bypass", "secret": f.bypass})
	case route == "DELETE bypass":
		f.bypass = ""
		write(204, nil)
	case route == "GET hooks":
		list := []any{}
		for _, h := range f.hooks {
			list = append(list, map[string]any{"id": h["id"], "name": h["name"], "branches": h["branches"], "created_at": 1, "fired_at": nil, "made_by": "operator"})
		}
		write(200, map[string]any{"hooks": list})
	case route == "POST hooks":
		f.next++
		id := fmt.Sprintf("hk_%d", f.next)
		branches, ok := body["branches"]
		if !ok {
			branches = []any{"*"}
		}
		h := map[string]any{"id": id, "name": body["name"], "branches": branches, "token": fmt.Sprintf("rlb_fake%d", f.next)}
		f.hooks[id] = h
		write(201, map[string]any{"hook": map[string]any{"id": id, "name": h["name"], "branches": branches}, "path": "/v1/previews/hooks/" + h["token"].(string)})
	case r.Method == "DELETE" && strings.HasPrefix(rest, "hooks/"):
		if _, ok := f.hooks[strings.TrimPrefix(rest, "hooks/")]; !ok {
			write(404, map[string]string{"error": "no such hook"})
			return
		}
		delete(f.hooks, strings.TrimPrefix(rest, "hooks/"))
		write(204, nil)
	default:
		write(404, map[string]string{"error": "no route " + route})
	}
}

// sensitiveIn fails a plan that would show any of a resource's `attrs`.
type sensitiveIn struct {
	resource string
	attrs    []string
}

func (s sensitiveIn) CheckPlan(_ context.Context, req plancheck.CheckPlanRequest, resp *plancheck.CheckPlanResponse) {
	for _, rc := range req.Plan.ResourceChanges {
		if rc.Address != s.resource {
			continue
		}
		hidden, _ := rc.Change.AfterSensitive.(map[string]any)
		for _, a := range s.attrs {
			if hidden[a] != true {
				resp.Error = fmt.Errorf("%s.%s shows in the plan", s.resource, a)
			}
		}
		return
	}
	resp.Error = fmt.Errorf("%s isn't in the plan", s.resource)
}

// A project's preview rules, its bypass secret and a deploy hook, as code: made, changed in place
// (or replaced, for a new secret or URL), a change made elsewhere seen, imported, destroyed. The
// sign-ins' passwords are written as the configuration has them, never shown in a plan, and
// roll's *** for them never reaches the state.
func TestPreviewsAsCode(t *testing.T) {
	t.Parallel()
	f := newFakePreviews()
	srv := httptest.NewServer(f)
	defer srv.Close()
	const typed, posted = "fake-login-typed", "fake-login-posted"
	hcl := func(ttl, rotation int, mask string) string {
		return fmt.Sprintf(`
provider "roll" {
  api_url = %q
  token   = "rlt_terraform"
  project = "prj_a"
}
resource "roll_preview_settings" "rules" {
  enabled       = true
  access        = "team"
  egress        = "roll"
  egress_hosts  = ["api.stripe.com"]
  ttl_hours     = %d
  max_usd_month = 50
  masking       = { "postgres:orders" = { "public.users.email" = %q } }
  env           = { LOG_LEVEL = "debug", STRIPE_KEY = "roll://staging/STRIPE_KEY" }
  settings = jsonencode({
    github = { comment = false }
    checks = { screenshot = true }
    seed   = { image = "postgres:18-alpine", run = "psql -f seed.sql" }
  })
  checks_login = jsonencode({ page = "/login", steps = [{ type = ["#user", "$QA_USER"] }, { type = ["#password", %q] }, { click = "button" }] })
  replay_login = jsonencode({ path = "/api/login", body = { user = "$QA_USER", password = %q } })
}
resource "roll_preview_bypass" "ci" {
  rotation = %d
}
resource "roll_preview_deploy_hook" "cms" {
  name     = "cms"
  branches = ["main"]
  rotation = %d
}
`, srv.URL, ttl, mask, typed, posted, rotation, rotation)
	}
	fake := func(check func() error) resource.TestCheckFunc {
		return func(*terraform.State) error {
			f.mu.Lock()
			defer f.mu.Unlock()
			return check()
		}
	}
	// What the state holds is what roll has: the live secret and hook.
	live := func(s *terraform.State) error {
		attrs := func(n string) map[string]string { return s.RootModule().Resources[n].Primary.Attributes }
		f.mu.Lock()
		defer f.mu.Unlock()
		if got := attrs("roll_preview_bypass.ci")["secret"]; got != f.bypass {
			return fmt.Errorf("the state's bypass secret %q isn't the live one", got)
		}
		h := f.hooks[attrs("roll_preview_deploy_hook.cms")["id"]]
		if len(f.hooks) != 1 || h == nil || attrs("roll_preview_deploy_hook.cms")["url"] != srv.URL+"/v1/previews/hooks/"+h["token"].(string) {
			return fmt.Errorf("the state's hook isn't the live one: %v", f.hooks)
		}
		return nil
	}
	hidden := sensitiveIn{"roll_preview_settings.rules", []string{"env", "checks_login", "replay_login"}}
	var firstSecret string
	resource.UnitTest(t, resource.TestCase{
		ProtoV6ProviderFactories: map[string]func() (tfprotov6.ProviderServer, error){"roll": providerserver.NewProtocol6WithError(New("test")())},
		Steps: []resource.TestStep{
			{
				Config:           hcl(72, 0, "email"),
				ConfigPlanChecks: resource.ConfigPlanChecks{PreApply: []plancheck.PlanCheck{hidden, sensitiveIn{"roll_preview_bypass.ci", []string{"secret"}}, sensitiveIn{"roll_preview_deploy_hook.cms", []string{"url"}}}},
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("roll_preview_settings.rules", "id", "prj_a"),
					resource.TestCheckResourceAttr("roll_preview_settings.rules", "masking.postgres:orders.public.users.email", "email"),
					// Left out: roll's.
					resource.TestCheckResourceAttr("roll_preview_settings.rules", "warm", "true"),
					resource.TestCheckResourceAttr("roll_preview_settings.rules", "branches.0", "*"),
					resource.TestCheckResourceAttr("roll_preview_bypass.ci", "header", "x-roll-preview-bypass"),
					fake(func() error {
						s := f.settings
						gh, checks := s["github"].(map[string]any), s["checks"].(map[string]any)
						login, _ := json.Marshal(checks["login"])
						replay, _ := json.Marshal(s["replay_login"])
						if s["access"] != "team" || gh["comment"] != false || gh["status"] != true || checks["screenshot"] != true || s["seed"] == nil ||
							!strings.Contains(string(login), typed) || !strings.Contains(string(replay), posted) {
							return fmt.Errorf("roll's rules: %v", s)
						}
						return nil
					}),
					live,
					notInState(masked),
					func(s *terraform.State) error {
						firstSecret = s.RootModule().Resources["roll_preview_bypass.ci"].Primary.Attributes["secret"]
						return nil
					},
				),
			},
			{
				// Changed elsewhere: the sign-in types into another field. roll answers it as ***
				// too, but it isn't what the configuration writes: a change, and the apply puts the
				// configuration's back.
				PreConfig: func() {
					f.mu.Lock()
					defer f.mu.Unlock()
					f.settings["checks"].(map[string]any)["login"] = map[string]any{"page": "/login", "steps": []any{map[string]any{"type": []any{"#pw", "other"}}}}
				},
				Config: hcl(72, 0, "email"),
				ConfigPlanChecks: resource.ConfigPlanChecks{PreApply: []plancheck.PlanCheck{hidden,
					plancheck.ExpectResourceAction("roll_preview_settings.rules", plancheck.ResourceActionUpdate),
					plancheck.ExpectResourceAction("roll_preview_bypass.ci", plancheck.ResourceActionNoop),
					plancheck.ExpectResourceAction("roll_preview_deploy_hook.cms", plancheck.ResourceActionNoop)}},
				Check: resource.ComposeAggregateTestCheckFunc(
					fake(func() error {
						login, _ := json.Marshal(f.settings["checks"].(map[string]any)["login"])
						if !strings.Contains(string(login), typed) {
							return fmt.Errorf("not put back: %s", login)
						}
						return nil
					}),
					notInState(masked),
				),
			},
			{
				// In place: the rules. Replaced: the secret and the hook, whose old ones stop working.
				Config: hcl(24, 1, "redact"),
				ConfigPlanChecks: resource.ConfigPlanChecks{PreApply: []plancheck.PlanCheck{
					plancheck.ExpectResourceAction("roll_preview_settings.rules", plancheck.ResourceActionUpdate),
					plancheck.ExpectResourceAction("roll_preview_bypass.ci", plancheck.ResourceActionDestroyBeforeCreate),
					plancheck.ExpectResourceAction("roll_preview_deploy_hook.cms", plancheck.ResourceActionDestroyBeforeCreate)}},
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("roll_preview_settings.rules", "ttl_hours", "24"),
					fake(func() error {
						masks := f.settings["masking"].(map[string]any)["postgres:orders"].(map[string]any)
						if f.settings["ttl_hours"] != float64(24) || masks["public.users.email"] != "redact" || f.bypass == firstSecret {
							return fmt.Errorf("ttl %v, masks %v, bypass %q", f.settings["ttl_hours"], masks, f.bypass)
						}
						return nil
					}),
					live,
					notInState(masked),
				),
			},
			// What roll never shows again isn't imported: the secret, the hook's URL, the sealed rules.
			{ResourceName: "roll_preview_settings.rules", ImportState: true, ImportStateVerify: true, ImportStateId: "prj_a",
				ImportStateVerifyIgnore: []string{"env", "env_for", "settings", "checks_login", "replay_login"}},
			{ResourceName: "roll_preview_bypass.ci", ImportState: true, ImportStateVerify: true, ImportStateId: "prj_a", ImportStateVerifyIgnore: []string{"secret", "rotation"}},
			{ResourceName: "roll_preview_deploy_hook.cms", ImportState: true, ImportStateVerify: true, ImportStateIdFunc: func(s *terraform.State) (string, error) {
				return "prj_a/" + s.RootModule().Resources["roll_preview_deploy_hook.cms"].Primary.ID, nil
			}, ImportStateVerifyIgnore: []string{"url", "rotation"}},
		},
		CheckDestroy: func(*terraform.State) error {
			f.mu.Lock()
			defer f.mu.Unlock()
			if f.settings["enabled"] != false || f.bypass != "" || len(f.hooks) != 0 {
				return fmt.Errorf("left behind: enabled %v, bypass %q, hooks %v", f.settings["enabled"], f.bypass, f.hooks)
			}
			return nil
		},
	})
}

// A configuration written before the check rules moved to checks (github.screenshot, github_login)
// still applies them there, and plans nothing more once applied: roll answers them under checks,
// read as the same rules.
func TestPreviewOldCheckNamesStillPlan(t *testing.T) {
	t.Parallel()
	f := newFakePreviews()
	srv := httptest.NewServer(f)
	defer srv.Close()
	config := fmt.Sprintf(`
provider "roll" {
  api_url = %q
  token   = "rlt_terraform"
  project = "prj_a"
}
resource "roll_preview_settings" "rules" {
  enabled      = true
  settings     = jsonencode({ github = { comment = false, screenshot = true, pages = ["/pricing"] } })
  github_login = jsonencode({ page = "/login", steps = [{ type = ["#password", "fake-old-typed"] }] })
}
`, srv.URL)
	resource.UnitTest(t, resource.TestCase{
		ProtoV6ProviderFactories: map[string]func() (tfprotov6.ProviderServer, error){"roll": providerserver.NewProtocol6WithError(New("test")())},
		Steps: []resource.TestStep{
			{
				Config: config,
				Check: func(*terraform.State) error {
					f.mu.Lock()
					defer f.mu.Unlock()
					gh, checks := f.settings["github"].(map[string]any), f.settings["checks"].(map[string]any)
					login, _ := json.Marshal(checks["login"])
					if gh["comment"] != false || checks["screenshot"] != true || fmt.Sprint(checks["pages"]) != "[/pricing]" || !strings.Contains(string(login), "fake-old-typed") {
						return fmt.Errorf("roll's rules: %v", f.settings)
					}
					return nil
				},
			},
			{Config: config, ConfigPlanChecks: resource.ConfigPlanChecks{PreApply: []plancheck.PlanCheck{plancheck.ExpectEmptyPlan()}}},
		},
	})
}
