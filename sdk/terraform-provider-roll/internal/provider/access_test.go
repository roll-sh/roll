package provider

import (
	"encoding/json"
	"fmt"
	"net/http/httptest"
	"regexp"
	"slices"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/providerserver"
	"github.com/hashicorp/terraform-plugin-go/tfprotov6"
	"github.com/hashicorp/terraform-plugin-testing/helper/resource"
	"github.com/hashicorp/terraform-plugin-testing/terraform"
	"github.com/hashicorp/terraform-plugin-testing/tfversion"
)

// Access as code: a plan that would grant too much fails on roll's own decision before anything
// is made; then a token, the token policy and an MCP upstream are made, changed in place (the
// token's secret and the upstream's id stay), and adopted by import. An upstream's credential is
// sent once and is never in the state; a new project registers it again there; a policy setting
// this provider doesn't know survives it.
func TestAccessAsCode(t *testing.T) {
	t.Parallel()
	f := &fakeRolld{tokens: map[string]map[string]any{}, accessPolicy: map[string]any{"a_newer_setting": true}}
	srv := httptest.NewServer(f)
	defer srv.Close()
	config := func(actions string, maxDays, calls int, project ...string) string {
		home := ""
		if len(project) > 0 {
			home = fmt.Sprintf("project = %q", project[0])
		}
		return fmt.Sprintf(`
provider "roll" {
  api_url = %q
  token   = "rlt_terraform"
}
locals {
  rules = jsonencode([{ product = "postgres", resources = "*", actions = { %s } }])
}
data "roll_access_check" "delete" {
  method = "DELETE"
  path   = "/v1/projects/prj_a"
  rules  = local.rules
  lifecycle {
    postcondition {
      condition     = self.decision != "allow"
      error_message = "the agent never deletes a database without asking"
    }
  }
}
resource "roll_token" "agent" {
  name       = "agent"
  rules      = local.rules
  expires_at = "2030-01-01T00:00:00Z"
  depends_on = [data.roll_access_check.delete]
}
data "roll_access_simulation" "guardrail" {
  policy = jsonencode({ never = [{ product = "postgres", actions = ["read"], environments = ["production"] }] })
  lifecycle {
    postcondition {
      condition     = self.lost == 0
      error_message = "the guardrail would refuse requests that went through"
    }
  }
}
resource "roll_access_policy" "tokens" {
  max_days       = %d
  require_expiry = true
  approve_people = ["reveal", "admin"]
  approval_rules = jsonencode([{ product = "secrets", actions = ["reveal"], environments = ["production"], approvals = 2 }])
  never          = jsonencode([{ product = "postgres", actions = ["delete"], environments = ["production"] }])
}
resource "roll_mcp_upstream" "docs" {
  name                  = "docs"
  url                   = "https://mcp.example.com/v1/mcp"
  credential_wo         = "upstream-key-1"
  credential_wo_version = 1
  calls_per_minute      = %d
  %s
}
`, srv.URL, actions, maxDays, calls, home)
	}
	// What the fake holds: the one token, the policy as last PUT, and the one upstream.
	held := func(check func(token, policy, upstream map[string]any) error) resource.TestCheckFunc {
		return func(*terraform.State) error {
			f.mu.Lock()
			defer f.mu.Unlock()
			if len(f.tokens) != 1 || len(f.upstreams) != 1 {
				return fmt.Errorf("tokens %v, upstreams %v", f.tokens, f.upstreams)
			}
			return check(f.tokens["tok_1"], f.accessPolicy, f.upstreams["mcpu_1"])
		}
	}
	resource.UnitTest(t, resource.TestCase{
		TerraformVersionChecks:   []tfversion.TerraformVersionCheck{tfversion.SkipBelow(tfversion.Version1_11_0)},
		ProtoV6ProviderFactories: map[string]func() (tfprotov6.ProviderServer, error){"roll": providerserver.NewProtocol6WithError(New("test")())},
		Steps: []resource.TestStep{
			{Config: config(`read = "allow", delete = "allow"`, 90, 60), ExpectError: regexp.MustCompile(`(?s)never.*deletes.*database`)},
			{
				Config: config(`read = "allow", delete = "ask"`, 90, 60),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("data.roll_access_check.delete", "decision", "ask"),
					resource.TestCheckResourceAttr("data.roll_access_check.delete", "action", "delete"),
					resource.TestCheckResourceAttr("data.roll_access_simulation.guardrail", "replayed", "3"),
					resource.TestCheckResourceAttr("data.roll_access_simulation.guardrail", "rows", "[]"),
					resource.TestCheckResourceAttr("roll_token.agent", "id", "tok_1"),
					resource.TestCheckResourceAttr("roll_token.agent", "token", "rlt_made_tok_1"),
					resource.TestCheckResourceAttr("roll_access_policy.tokens", "approve_people.#", "2"),
					resource.TestCheckResourceAttr("roll_mcp_upstream.docs", "id", "mcpu_1"),
					resource.TestCheckResourceAttr("roll_mcp_upstream.docs", "origin", "https://mcp.example.com"),
					resource.TestCheckResourceAttr("roll_mcp_upstream.docs", "credential_header", "Authorization"),
					resource.TestCheckResourceAttr("roll_mcp_upstream.docs", "credential_scheme", "Bearer"),
					resource.TestCheckNoResourceAttr("roll_mcp_upstream.docs", "credential_wo"),
					held(func(token, policy, upstream map[string]any) error {
						rules, _ := json.Marshal(token["rules"])
						if string(rules) != `[{"actions":{"delete":"ask","read":"allow"},"product":"postgres","resources":"*"}]` || token["expires_at"] != float64(1893456000000) {
							return fmt.Errorf("token made: %v", token)
						}
						if policy["max_days"] != float64(90) || policy["require_expiry"] != true || policy["a_newer_setting"] != true || fmt.Sprint(policy["approval_rules"]) != "[map[actions:[reveal] approvals:2 environments:[production] product:secrets]]" || fmt.Sprint(policy["never"]) != "[map[actions:[delete] environments:[production] product:postgres]]" || policy["exempt_admins"] != false {
							return fmt.Errorf("policy sent: %v", policy)
						}
						if fmt.Sprint(upstream["limits"]) != "map[calls_per_minute:60 per_caller_per_minute:<nil>]" || !slices.Contains(f.received, "upstream-key-1") {
							return fmt.Errorf("upstream registered: %v, received %v", upstream, f.received)
						}
						return nil
					}),
				),
			},
			{
				// In place: the same token (its secret stays), the same upstream.
				Config: config(`read = "allow", delete = "ask", write = "allow"`, 30, 120),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("roll_token.agent", "id", "tok_1"),
					resource.TestCheckResourceAttr("roll_token.agent", "token", "rlt_made_tok_1"),
					resource.TestCheckResourceAttr("roll_mcp_upstream.docs", "id", "mcpu_1"),
					held(func(token, policy, upstream map[string]any) error {
						if rules := fmt.Sprint(token["rules"]); rules != "[map[actions:map[delete:ask read:allow write:allow] product:postgres resources:*]]" {
							return fmt.Errorf("rules %s", rules)
						}
						if policy["max_days"] != float64(30) || fmt.Sprint(upstream["limits"]) != "map[calls_per_minute:120 per_caller_per_minute:<nil>]" {
							return fmt.Errorf("policy %v, upstream %v", policy, upstream)
						}
						return nil
					}),
				),
			},
			{
				// Into a project: roll moves no upstream between projects, so it's registered again there.
				Config: config(`read = "allow", delete = "ask", write = "allow"`, 30, 120, "prj_shop"),
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("roll_mcp_upstream.docs", "id", "mcpu_2"),
					resource.TestCheckResourceAttr("roll_mcp_upstream.docs", "project", "prj_shop"),
					func(*terraform.State) error {
						f.mu.Lock()
						defer f.mu.Unlock()
						if u := f.upstreams["mcpu_2"]; len(f.upstreams) != 1 || u["project"] != "prj_shop" || f.received[len(f.received)-1] != "upstream-key-1" {
							return fmt.Errorf("upstreams %v, received %v", f.upstreams, f.received)
						}
						return nil
					},
				),
			},
			// Adopted by import: the token without its secret, the upstream without its URL (roll
			// answers neither), the policy whole.
			{ResourceName: "roll_token.agent", ImportState: true, ImportStateVerify: true, ImportStateVerifyIgnore: []string{"token"}},
			{ResourceName: "roll_mcp_upstream.docs", ImportState: true, ImportStateVerify: true, ImportStateVerifyIgnore: []string{"url", "credential_wo_version"}},
			{ResourceName: "roll_access_policy.tokens", ImportState: true, ImportStateId: "policy", ImportStateVerify: true},
		},
		CheckDestroy: func(*terraform.State) error {
			f.mu.Lock()
			defer f.mu.Unlock()
			if f.tokens["tok_1"]["revoked_at"] == nil || len(f.upstreams) != 0 || fmt.Sprint(f.accessPolicy) != "map[a_newer_setting:true]" {
				return fmt.Errorf("left behind: tokens %v, upstreams %v, policy %v", f.tokens, f.upstreams, f.accessPolicy)
			}
			return nil
		},
	})
}
