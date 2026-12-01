package provider

import (
	"fmt"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/hashicorp/terraform-plugin-framework/providerserver"
	"github.com/hashicorp/terraform-plugin-go/tfprotov6"
	"github.com/hashicorp/terraform-plugin-testing/config"
	"github.com/hashicorp/terraform-plugin-testing/helper/resource"
	"github.com/hashicorp/terraform-plugin-testing/plancheck"
	"github.com/hashicorp/terraform-plugin-testing/terraform"
	"github.com/hashicorp/terraform-plugin-testing/tfversion"
)

// A project's status page, an image service's registry login and its deploy hook, as code:
// made, changed in place, imported, destroyed. The service carries its login when it's made, so
// its first deploy pulls the private image; roll_app_registry_login rotates it after. The
// registry's password is write-only (in no plan and no state); the hook's URL is kept from the
// one answer that has it.
func TestAppsProjectAsCode(t *testing.T) {
	t.Parallel()
	f := newFakeApps()
	srv := httptest.NewServer(f)
	defer srv.Close()
	const pw1, pw2 = "ghp_fake_registry_one", "ghp_fake_registry_two"
	hcl := func(title, check, user string, version, rotation int) string {
		return fmt.Sprintf(`
provider "roll" {
  api_url = %q
  token   = "rlt_terraform"
  project = "prj_a"
}
# A credential comes in as an ephemeral variable: never in the plan.
variable "registry_password" {
  type      = string
  sensitive = true
  ephemeral = true
}
resource "roll_app_service" "web" {
  name  = "web"
  image = "ghcr.io/acme/web:1"
  # Wholly unknown while Terraform validates (a variable's value isn't read then).
  registry_wo = var.registry_password != "" ? { username = "deploy", password = var.registry_password } : null
}
resource "roll_app_status_page" "page" {
  title = %q
  items = [
    { service = roll_app_service.web.id, check = %q },
    { service = roll_app_service.web.id, environment = "staging", heartbeat = "nightly" },
  ]
}
resource "roll_app_registry_login" "ghcr" {
  service             = roll_app_service.web.id
  username            = %q
  password_wo         = var.registry_password
  password_wo_version = %d
}
resource "roll_app_deploy_hook" "ci" {
  service  = roll_app_service.web.id
  rotation = %d
}
`, srv.URL, title, check, user, version, rotation)
	}
	vars := func(pw string) config.Variables {
		return config.Variables{"registry_password": config.StringVariable(pw)}
	}
	// The fake's state, read under its lock.
	fake := func(check func() error) resource.TestCheckFunc {
		return func(*terraform.State) error {
			f.mu.Lock()
			defer f.mu.Unlock()
			return check()
		}
	}
	// The hook's URL in the state is the live one, with the API's base in front.
	hookLive := func(s *terraform.State) error {
		u := s.RootModule().Resources["roll_app_deploy_hook.ci"].Primary.Attributes["url"]
		f.mu.Lock()
		defer f.mu.Unlock()
		if len(f.hooks) != 1 {
			return fmt.Errorf("hooks: %v", f.hooks)
		}
		for id, token := range f.hooks {
			if u != srv.URL+"/v1/apps/hooks/"+id+"/"+token {
				return fmt.Errorf("the state's hook %q isn't the live one", u)
			}
		}
		return nil
	}
	var firstHook string
	resource.UnitTest(t, resource.TestCase{
		ProtoV6ProviderFactories: map[string]func() (tfprotov6.ProviderServer, error){"roll": providerserver.NewProtocol6WithError(New("test")())},
		TerraformVersionChecks:   []tfversion.TerraformVersionCheck{tfversion.SkipBelow(tfversion.Version1_11_0)},
		Steps: []resource.TestStep{
			{
				Config:           hcl("Acme", "home", "deploy", 1, 0),
				ConfigVariables:  vars(pw1),
				ConfigPlanChecks: resource.ConfigPlanChecks{PreApply: []plancheck.PlanCheck{noneOf{pw1}}},
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("roll_app_status_page.page", "id", "prj_a"),
					resource.TestCheckResourceAttr("roll_app_status_page.page", "url", "https://status-k3x9.up.roll.site"),
					resource.TestCheckResourceAttr("roll_app_status_page.page", "items.0.environment", "production"),
					resource.TestCheckNoResourceAttr("roll_app_status_page.page", "items.0.heartbeat"),
					resource.TestCheckResourceAttr("roll_app_registry_login.ghcr", "kind", "basic"),
					resource.TestCheckResourceAttr("roll_app_registry_login.ghcr", "server", "ghcr.io"),
					fake(func() error {
						if f.page["title"] != "Acme" || len(f.page["items"].([]any)) != 2 || len(f.pulls) != 1 {
							return fmt.Errorf("page %v, logins %d", f.page, len(f.pulls))
						}
						for _, pw := range f.first {
							if pw != pw1 {
								return fmt.Errorf("the first deploy pulled without the login")
							}
						}
						for _, pw := range f.pulls {
							if pw != pw1 {
								return fmt.Errorf("the registry wasn't sent the password")
							}
						}
						return nil
					}),
					hookLive,
					func(s *terraform.State) error {
						firstHook = s.RootModule().Resources["roll_app_deploy_hook.ci"].Primary.Attributes["url"]
						return nil
					},
					notInState(pw1),
				),
			},
			{
				// In place: the page's title and items, a new login (its version bumped) and a
				// rotated hook, whose old URL stops working.
				Config:          hcl("Acme status", "api", "robot", 2, 1),
				ConfigVariables: vars(pw2),
				ConfigPlanChecks: resource.ConfigPlanChecks{PreApply: []plancheck.PlanCheck{noneOf{pw2},
					plancheck.ExpectResourceAction("roll_app_service.web", plancheck.ResourceActionNoop),
					plancheck.ExpectResourceAction("roll_app_status_page.page", plancheck.ResourceActionUpdate),
					plancheck.ExpectResourceAction("roll_app_registry_login.ghcr", plancheck.ResourceActionUpdate),
					plancheck.ExpectResourceAction("roll_app_deploy_hook.ci", plancheck.ResourceActionUpdate)}},
				Check: resource.ComposeAggregateTestCheckFunc(
					resource.TestCheckResourceAttr("roll_app_status_page.page", "title", "Acme status"),
					resource.TestCheckResourceAttr("roll_app_status_page.page", "items.0.check", "api"),
					resource.TestCheckResourceAttr("roll_app_registry_login.ghcr", "username", "robot"),
					fake(func() error {
						for _, pw := range f.pulls {
							if pw != pw2 {
								return fmt.Errorf("the registry wasn't sent the new password")
							}
						}
						return nil
					}),
					hookLive,
					func(s *terraform.State) error {
						if u := s.RootModule().Resources["roll_app_deploy_hook.ci"].Primary.Attributes["url"]; u == firstHook || !strings.HasPrefix(u, srv.URL) {
							return fmt.Errorf("the hook wasn't rotated: %q", u)
						}
						return nil
					},
					notInState(pw1, pw2),
				),
			},
			// What roll never shows again isn't imported: the password's version and the hook's URL.
			{ResourceName: "roll_app_status_page.page", ImportState: true, ImportStateVerify: true, ImportStateId: "prj_a", ConfigVariables: vars(pw2)},
			{ResourceName: "roll_app_registry_login.ghcr", ImportState: true, ImportStateVerify: true, ImportStateVerifyIgnore: []string{"password_wo_version"}, ImportStateIdFunc: idOf("roll_app_registry_login.ghcr"), ConfigVariables: vars(pw2)},
			{ResourceName: "roll_app_deploy_hook.ci", ImportState: true, ImportStateVerify: true, ImportStateVerifyIgnore: []string{"url", "rotation"}, ImportStateIdFunc: idOf("roll_app_deploy_hook.ci"), ConfigVariables: vars(pw2)},
		},
		CheckDestroy: func(*terraform.State) error {
			f.mu.Lock()
			defer f.mu.Unlock()
			if f.page != nil || len(f.pulls)+len(f.hooks)+len(f.services) != 0 {
				return fmt.Errorf("left behind: %v %d %v %v", f.page, len(f.pulls), f.hooks, f.services)
			}
			return nil
		},
	})
}
