package provider

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/providerserver"
	"github.com/hashicorp/terraform-plugin-go/tfprotov6"
	"github.com/hashicorp/terraform-plugin-testing/helper/resource"
	"github.com/hashicorp/terraform-plugin-testing/terraform"
	"github.com/hashicorp/terraform-plugin-testing/tfversion"
)

// fakeGateway is what the fake's one upstream MCP server lists (tool → the hash of its definition
// now), the digests of the findings in some of them, each upstream's pins, and the hook secrets
// roll made.
type fakeGateway struct {
	listed   map[string]string
	findings map[string]string
	pins     map[string]map[string]*fakePin
	secrets  []string
}

type fakePin struct {
	hash     string
	curation map[string]any
}

func stdioView(s map[string]any, service string) map[string]any {
	v := map[string]any{"args": s["args"], "env": s["env"], "hosts": s["hosts"], "service": service, "environment": "mcp"}
	for _, k := range []string{"image", "package"} {
		if s[k] != nil {
			v[k] = s[k]
		}
	}
	return v
}

func (g *fakeGateway) annotate(t map[string]any, name string) {
	t["findings"] = []any{}
	if d, ok := g.findings[name]; ok {
		t["findings"], t["findings_digest"] = []any{map[string]any{"kind": "instructions", "field": "description", "span": "you must"}}, d
	}
}

// gatewayView is GET /v1/mcp/upstreams/{id} as roll answers it: each pin against what the
// upstream lists now (offered, or held as changed or gone) and what it lists that isn't pinned.
func (f *fakeRolld) gatewayView(id string) map[string]any {
	v := map[string]any{}
	for k, x := range f.upstreams[id] {
		v[k] = x
	}
	tools, unpinned := []any{}, []any{}
	pins := f.gw.pins[id]
	for name, p := range pins {
		t := map[string]any{"name": name, "hash": p.hash, "state": "offered", "curation": p.curation}
		switch now, ok := f.gw.listed[name]; {
		case !ok:
			t["state"], t["held"] = "held", "gone"
		case now != p.hash:
			t["state"], t["held"], t["now_hash"] = "held", "changed", now
		}
		f.gw.annotate(t, name)
		tools = append(tools, t)
	}
	for name, hash := range f.gw.listed {
		if pins[name] == nil {
			t := map[string]any{"name": name, "reason": "new", "now_hash": hash}
			f.gw.annotate(t, name)
			unpinned = append(unpinned, t)
		}
	}
	v["tools"], v["unpinned"], v["prompts"], v["resources"], v["unpinned_prompts"], v["unpinned_resources"] = tools, unpinned, []any{}, []any{}, []any{}, []any{}
	v["reachable"], v["error"] = true, nil
	return v
}

// gatewaySub serves an upstream's review, a pinned tool's curation, its hook and its recording,
// refusing as roll does: a hash the upstream doesn't list now is a 409 moved, a tool with
// findings pinned without their digest a 409 unacknowledged.
func (f *fakeRolld) gatewaySub(r *http.Request, id, sub string, b map[string]any, write func(int, any)) {
	u := f.upstreams[id]
	if u == nil {
		write(404, map[string]string{"error": "no upstream " + id})
		return
	}
	if f.gw.pins[id] == nil {
		f.gw.pins[id] = map[string]*fakePin{}
	}
	pins := f.gw.pins[id]
	switch {
	case sub == "review" && r.Method == http.MethodPost:
		wanted, _ := b["tools"].(map[string]any)
		acks, _ := b["acknowledge"].(map[string]any)
		for name, hash := range wanted {
			if f.gw.listed[name] != hash {
				write(409, map[string]any{"error": name + " moved since it was read", "code": "moved"})
				return
			}
			if d, ok := f.gw.findings[name]; ok && (pins[name] == nil || pins[name].hash != hash) && acks[name] != d {
				write(409, map[string]any{"error": name + "'s findings aren't acknowledged", "code": "unacknowledged"})
				return
			}
		}
		next := map[string]*fakePin{}
		for name, hash := range wanted {
			p := &fakePin{hash: hash.(string), curation: map[string]any{"alias": nil, "description": nil, "hidden": false, "action": nil, "resource_arg": nil, "constraints": map[string]any{}}}
			if was := pins[name]; was != nil {
				p.curation = was.curation
			}
			next[name] = p
		}
		f.gw.pins[id] = next
		write(200, f.gatewayView(id))
	case strings.HasPrefix(sub, "tools/") && strings.HasSuffix(sub, "/curation") && r.Method == http.MethodPut:
		p := pins[strings.TrimSuffix(strings.TrimPrefix(sub, "tools/"), "/curation")]
		if p == nil {
			write(404, map[string]string{"error": "not pinned"})
			return
		}
		for k, v := range b {
			switch {
			case k == "hidden" && v == nil:
				v = false
			case k == "constraints" && v == nil:
				v = map[string]any{}
			}
			p.curation[k] = v
		}
		write(200, map[string]any{"curation": p.curation})
	case sub == "hook" && r.Method == http.MethodPut:
		origin := strings.Join(strings.SplitN(fmt.Sprint(b["url"]), "/", 4)[:3], "/")
		secret := fmt.Sprintf("whsec_fake_%d", len(f.gw.secrets)+1)
		f.gw.secrets = append(f.gw.secrets, secret)
		u["hook"] = map[string]any{"origin": origin, "set_at": 1, "set_by": "operator"}
		write(200, map[string]any{"upstream": id, "name": u["name"], "hook": u["hook"], "secret": secret})
	case sub == "recording" && r.Method == http.MethodPut:
		days := b["retention_days"]
		if days == nil {
			days = 30
		}
		u["recording"] = map[string]any{"retention_days": days, "set_at": 1, "set_by": "operator"}
		write(200, u)
	case (sub == "hook" || sub == "recording") && r.Method == http.MethodDelete:
		u[sub] = nil
		write(204, nil)
	default:
		write(404, map[string]string{"error": "no route"})
	}
}

// The gateway as code: a stdio server registered in a project (its credential sent once, never
// in the state) and changed in place; an upstream's tools pinned by the hashes in the
// configuration (one with findings only with their digest), one curated with argument
// constraints, a hook whose secret goes to a file and never the state, recording and masking. Each is
// adopted by import. When the upstream changes a definition the plan shows it, and applying the
// reviewed hash is refused until the configuration names the new one.
func TestMcpGatewayAsCode(t *testing.T) {
	t.Parallel()
	f := &fakeRolld{tokens: map[string]map[string]any{}, gw: &fakeGateway{listed: map[string]string{"search": "h-search-1", "refund": "h-refund-1", "lookup": "h-lookup-1"}, findings: map[string]string{"refund": "fd-refund"}, pins: map[string]map[string]*fakePin{}}}
	srv := httptest.NewServer(f)
	defer srv.Close()
	secretFile := filepath.Join(t.TempDir(), "hook-secret")
	config := func(version, hosts, searchHash string) string {
		return fmt.Sprintf(`
provider "roll" {
  api_url = %q
  token   = "rlt_terraform"
}
resource "roll_mcp_upstream" "files" {
  name                  = "files"
  project               = "prj_shop"
  credential_wo         = "files-key-1"
  credential_wo_version = 1
  stdio = {
    package = "npm:@acme/files-mcp@%s"
    args    = ["--root", "/data"]
    env     = "FILES_TOKEN"
    hosts   = %s
  }
}
resource "roll_mcp_upstream" "pay" {
  name       = "pay"
  url        = "https://mcp.example.com/pay/mcp"
  depends_on = [roll_mcp_upstream.files] # so the ids the imports name are known: files mcpu_1, pay mcpu_2
}
resource "roll_mcp_upstream_pins" "pay" {
  upstream = roll_mcp_upstream.pay.id
  tools = {
    search = { hash = %q }
    refund = { hash = "h-refund-1", acknowledge = "fd-refund" }
  }
}
resource "roll_mcp_tool_curation" "refund" {
  upstream    = roll_mcp_upstream.pay.id
  name        = "refund"
  alias       = "refund_payment"
  action      = "delete"
  constraints = jsonencode({ small = { amount = { max = 500 } } })
  depends_on  = [roll_mcp_upstream_pins.pay]
}
resource "roll_mcp_upstream_hook" "pay" {
  upstream    = roll_mcp_upstream.pay.id
  url         = "https://hooks.example.com/roll/k3y"
  secret_file = %q
}
resource "roll_mcp_upstream_recording" "pay" {
  upstream       = roll_mcp_upstream.pay.id
  retention_days = 7
}
resource "roll_mcp_upstream_mask" "pay" {
  upstream = roll_mcp_upstream.pay.id
  kinds    = ["card", "iban"]
}
`, srv.URL, version, hosts, searchHash, secretFile)
	}
	held := func(check func(files, pay map[string]any, pins map[string]*fakePin) error) resource.TestCheckFunc {
		return func(*terraform.State) error {
			f.mu.Lock()
			defer f.mu.Unlock()
			named := func(n string) map[string]any {
				for _, u := range f.upstreams {
					if u["name"] == n {
						return u
					}
				}
				return map[string]any{}
			}
			return check(named("files"), named("pay"), f.gw.pins[fmt.Sprint(named("pay")["id"])])
		}
	}
	// No secret roll made or was sent is anywhere in the state.
	noSecrets := func(s *terraform.State) error {
		for name, r := range s.RootModule().Resources {
			for k, v := range r.Primary.Attributes {
				if strings.Contains(v, "whsec_") || strings.Contains(v, "files-key") {
					return fmt.Errorf("%s.%s holds a secret", name, k)
				}
			}
		}
		return nil
	}
	resource.UnitTest(t, resource.TestCase{
		TerraformVersionChecks:   []tfversion.TerraformVersionCheck{tfversion.SkipBelow(tfversion.Version1_11_0)},
		ProtoV6ProviderFactories: map[string]func() (tfprotov6.ProviderServer, error){"roll": providerserver.NewProtocol6WithError(New("test")())},
		Steps: []resource.TestStep{
			{
				Config: config("1.0.0", `["api.acme.dev"]`, "h-search-1"),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("roll_mcp_upstream.files", "origin", "apps://svc_1/mcp"),
					resource.TestCheckResourceAttr("roll_mcp_upstream.files", "stdio.service", "svc_1"),
					resource.TestCheckResourceAttr("roll_mcp_upstream_pins.pay", "unpinned.lookup", "h-lookup-1"),
					resource.TestCheckResourceAttr("roll_mcp_upstream_hook.pay", "origin", "https://hooks.example.com"),
					resource.TestCheckResourceAttr("roll_mcp_upstream_recording.pay", "retention_days", "7"),
					noSecrets,
					held(func(files, pay map[string]any, pins map[string]*fakePin) error {
						if s := files["stdio"].(map[string]any); s["package"] != "npm:@acme/files-mcp@1.0.0" || s["env"] != "FILES_TOKEN" || fmt.Sprint(s["hosts"]) != "[api.acme.dev]" || !slices.Contains(f.received, "files-key-1") {
							return fmt.Errorf("stdio %v, received %v", files, f.received)
						}
						if len(pins) != 2 || pins["search"].hash != "h-search-1" || pins["refund"].hash != "h-refund-1" {
							return fmt.Errorf("pins %v", pins)
						}
						if c := pins["refund"].curation; c["alias"] != "refund_payment" || c["action"] != "delete" || fmt.Sprint(c["constraints"]) != "map[small:map[amount:map[max:500]]]" || c["description"] != nil {
							return fmt.Errorf("curation %v", c)
						}
						if pay["recording"].(map[string]any)["retention_days"] != float64(7) {
							return fmt.Errorf("recording %v", pay["recording"])
						}
						if fmt.Sprint(pay["mask"]) != "[card iban]" {
							return fmt.Errorf("mask %v", pay["mask"])
						}
						text, err := os.ReadFile(secretFile)
						if info, _ := os.Stat(secretFile); err != nil || string(text) != "whsec_fake_1\n" || info.Mode().Perm() != 0o600 {
							return fmt.Errorf("secret file %q, %v", text, err)
						}
						return nil
					}),
				),
			},
			{
				// A new version and hosts deploy it again in place: the same upstream.
				Config: config("1.1.0", `["api.acme.dev", "*.acme-cdn.net"]`, "h-search-1"),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("roll_mcp_upstream.files", "id", "mcpu_1"),
					held(func(files, _ map[string]any, _ map[string]*fakePin) error {
						if s := files["stdio"].(map[string]any); s["package"] != "npm:@acme/files-mcp@1.1.0" || fmt.Sprint(s["hosts"]) != "[api.acme.dev *.acme-cdn.net]" || s["service"] != "svc_1" {
							return fmt.Errorf("stdio %v", s)
						}
						return nil
					}),
				),
			},
			// Adopted by import: what roll answers. An acknowledgement is the configuration's, a
			// hook's URL and secret file aren't answered, and a credential never is.
			{ResourceName: "roll_mcp_upstream.files", ImportState: true, ImportStateVerify: true, ImportStateVerifyIgnore: []string{"credential_wo_version"}},
			{ResourceName: "roll_mcp_upstream_pins.pay", ImportState: true, ImportStateId: "mcpu_2", ImportStateVerify: true, ImportStateVerifyIgnore: []string{"tools.refund.acknowledge"}},
			{ResourceName: "roll_mcp_tool_curation.refund", ImportState: true, ImportStateId: "mcpu_2/refund", ImportStateVerify: true},
			{ResourceName: "roll_mcp_upstream_hook.pay", ImportState: true, ImportStateId: "mcpu_2", ImportStateVerify: true, ImportStateVerifyIgnore: []string{"url", "secret_file"}},
			{ResourceName: "roll_mcp_upstream_recording.pay", ImportState: true, ImportStateId: "mcpu_2", ImportStateVerify: true},
			{ResourceName: "roll_mcp_upstream_mask.pay", ImportState: true, ImportStateId: "mcpu_2", ImportStateVerify: true},
			{
				// The upstream changes search's definition: the plan shows the hash it lists now.
				PreConfig: func() {
					f.mu.Lock()
					f.gw.listed["search"] = "h-search-2"
					f.mu.Unlock()
				},
				Config:             config("1.1.0", `["api.acme.dev", "*.acme-cdn.net"]`, "h-search-1"),
				PlanOnly:           true,
				ExpectNonEmptyPlan: true,
			},
			{
				// Refreshed, it's held (offered to nobody, so out of tools) and listed with its hash now.
				RefreshState:       true,
				ExpectNonEmptyPlan: true,
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckNoResourceAttr("roll_mcp_upstream_pins.pay", "tools.search.hash"),
					resource.TestCheckResourceAttr("roll_mcp_upstream_pins.pay", "unpinned.search", "h-search-2"),
				),
			},
			{
				// Pinning the reviewed hash is refused: nothing is pinned until a person reads it.
				Config:      config("1.1.0", `["api.acme.dev", "*.acme-cdn.net"]`, "h-search-1"),
				ExpectError: regexp.MustCompile(`changed since it was reviewed`),
			},
			{
				// Read again and reviewed: the new hash is pinned, the curation kept.
				Config: config("1.1.0", `["api.acme.dev", "*.acme-cdn.net"]`, "h-search-2"),
				Check: held(func(_, _ map[string]any, pins map[string]*fakePin) error {
					if pins["search"].hash != "h-search-2" || pins["refund"].curation["alias"] != "refund_payment" {
						return fmt.Errorf("search %v, refund %v", *pins["search"], *pins["refund"])
					}
					return nil
				}),
			},
		},
		CheckDestroy: func(*terraform.State) error {
			f.mu.Lock()
			defer f.mu.Unlock()
			if len(f.upstreams) != 0 {
				text, _ := json.Marshal(f.upstreams)
				return fmt.Errorf("left behind: %s", text)
			}
			return nil
		},
	})
}
