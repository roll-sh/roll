package provider

import (
	"context"
	"net/http"
	"net/url"
	"strings"

	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/listdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// The rest of a project's roll apps as code (docs/apps/http-api.md): its status page, a
// service's registry login and an environment's deploy hook.

// ── roll_app_status_page ──

type appStatusPageResource struct{ c *client }

type appStatusPageModel struct {
	ID      types.String `tfsdk:"id"`
	Project types.String `tfsdk:"project"`
	Title   types.String `tfsdk:"title"`
	Items   types.List   `tfsdk:"items"`
	URL     types.String `tfsdk:"url"`
}

type appStatusItemModel struct {
	Service     types.String `tfsdk:"service"`
	Environment types.String `tfsdk:"environment"`
	Check       types.String `tfsdk:"check"`
	Heartbeat   types.String `tfsdk:"heartbeat"`
}

var appStatusItemType = types.ObjectType{AttrTypes: map[string]attr.Type{"service": types.StringType, "environment": types.StringType, "check": types.StringType, "heartbeat": types.StringType}}

// A page's item, as the API takes and answers it: one check or heartbeat of an environment.
type appStatusItem struct {
	Service     string  `json:"service"`
	Environment string  `json:"environment"`
	Check       *string `json:"check,omitempty"`
	Heartbeat   *string `json:"heartbeat,omitempty"`
}

type appStatusPage struct {
	Title string          `json:"title"`
	URL   string          `json:"url"`
	Items []appStatusItem `json:"items"`
}

func newAppStatusPageResource() resource.Resource { return &appStatusPageResource{} }

func (r *appStatusPageResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_app_status_page"
}

func (r *appStatusPageResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	keep := []planmodifier.String{stringplanmodifier.UseStateForUnknown()}
	resp.Schema = schema.Schema{
		Description: "A project's public status page (one a project) and what it shows. Its incidents are posted by people as they happen, not declared here. It makes the project's service names public, so making or changing it takes admin on the project's apps.",
		Attributes: map[string]schema.Attribute{
			"id":      schema.StringAttribute{Computed: true, PlanModifiers: keep, Description: "The project's id."},
			"project": schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: append([]planmodifier.String{stringplanmodifier.RequiresReplace()}, keep...), Description: "prj_…; the provider's project when left out."},
			"title":   schema.StringAttribute{Optional: true, Computed: true, Default: stringdefault.StaticString("Status"), Validators: []validator.String{stringvalidator.LengthBetween(1, 80)}, Description: "Its heading, 1–80 characters on one line (Status when left out)."},
			"items": schema.ListNestedAttribute{Optional: true, Computed: true, Default: listdefault.StaticValue(types.ListValueMust(appStatusItemType, []attr.Value{})),
				Description: "What it shows, in order, at most 50. None: every check and heartbeat of the project's environments.",
				NestedObject: schema.NestedAttributeObject{Attributes: map[string]schema.Attribute{
					"service":     schema.StringAttribute{Required: true, Validators: []validator.String{stringvalidator.RegexMatches(serviceID, "is a service's id (svc_…, as roll_app_service's id), not its name")}, Description: "The service, by id (`roll_app_service.web.id`)."},
					"environment": schema.StringAttribute{Optional: true, Computed: true, Default: stringdefault.StaticString("production"), Description: "Its environment (production when left out)."},
					"check":       schema.StringAttribute{Optional: true, Validators: []validator.String{stringvalidator.ExactlyOneOf(path.MatchRelative().AtParent().AtName("heartbeat"))}, Description: "One of the environment's uptime checks, by name. One of check and heartbeat."},
					"heartbeat":   schema.StringAttribute{Optional: true, Description: "One of the environment's heartbeats, by name."},
				}},
			},
			"url": schema.StringAttribute{Computed: true, PlanModifiers: keep, Description: "Where it answers (`status-<slug>` on roll's domain): kept for as long as the page is."},
		},
	}
}

func (r *appStatusPageResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	r.c = configure(req)
}

func (m *appStatusPageModel) path() string {
	return "/v1/apps/projects/" + url.PathEscape(m.Project.ValueString()) + "/status-page"
}

func (m *appStatusPageModel) fill(p *appStatusPage) {
	items := make([]attr.Value, len(p.Items))
	for i, it := range p.Items {
		items[i] = types.ObjectValueMust(appStatusItemType.AttrTypes, map[string]attr.Value{
			"service": types.StringValue(it.Service), "environment": types.StringValue(it.Environment),
			"check": types.StringPointerValue(it.Check), "heartbeat": types.StringPointerValue(it.Heartbeat),
		})
	}
	m.ID, m.Title, m.URL = m.Project, types.StringValue(p.Title), types.StringValue(p.URL)
	m.Items = types.ListValueMust(appStatusItemType, items)
}

// put makes the page or changes it (its address kept): the PUT is the whole page.
func (r *appStatusPageResource) put(ctx context.Context, m *appStatusPageModel, d *diag.Diagnostics) *appStatusPage {
	var planned []appStatusItemModel
	if d.Append(m.Items.ElementsAs(ctx, &planned, false)...); d.HasError() {
		return nil
	}
	items := make([]appStatusItem, len(planned))
	for i, it := range planned {
		items[i] = appStatusItem{Service: it.Service.ValueString(), Environment: it.Environment.ValueString(), Check: it.Check.ValueStringPointer(), Heartbeat: it.Heartbeat.ValueStringPointer()}
	}
	var p appStatusPage
	if err := r.c.call(ctx, http.MethodPut, m.path(), map[string]any{"title": m.Title.ValueString(), "items": items}, &p); err != nil {
		d.AddError("putting up the status page", err.Error())
		return nil
	}
	return &p
}

func (r *appStatusPageResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m appStatusPageModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	p, ok := project(r.c, m.Project)
	if !ok {
		resp.Diagnostics.AddAttributeError(path.Root("project"), "which project?", "set project here or on the provider (ROLL_PROJECT)")
		return
	}
	m.Project = types.StringValue(p)
	if page := r.put(ctx, &m, &resp.Diagnostics); page != nil {
		m.fill(page)
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

func (r *appStatusPageResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m appStatusPageModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	var p appStatusPage
	if err := r.c.call(ctx, http.MethodGet, m.path(), nil, &p); notFound(err) {
		resp.State.RemoveResource(ctx)
		return
	} else if err != nil {
		resp.Diagnostics.AddError("reading the status page", err.Error())
		return
	}
	m.fill(&p)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *appStatusPageResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m appStatusPageModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if page := r.put(ctx, &m, &resp.Diagnostics); page != nil {
		m.fill(page)
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

// Delete takes the page down, and its own domain with it.
func (r *appStatusPageResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m appStatusPageModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if err := r.c.call(ctx, http.MethodDelete, m.path(), nil, nil); err != nil && !notFound(err) {
		resp.Diagnostics.AddError("taking the status page down", err.Error())
	}
}

// ImportState takes the project's id.
func (r *appStatusPageResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importParts(ctx, req, resp, "prj_…", "project")
}

// ── roll_app_registry_login ──

type appRegistryLoginResource struct{ c *client }

type appRegistryLoginModel struct {
	ID                types.String `tfsdk:"id"`
	Service           types.String `tfsdk:"service"`
	Kind              types.String `tfsdk:"kind"`
	Server            types.String `tfsdk:"server"`
	Username          types.String `tfsdk:"username"`
	Region            types.String `tfsdk:"region"`
	PasswordWO        types.String `tfsdk:"password_wo"`
	PasswordWOVersion types.Int64  `tfsdk:"password_wo_version"`
}

// The service's `registry`, as answered: never its password.
type appRegistry struct {
	Server   string  `json:"server"`
	Username string  `json:"username"`
	Kind     *string `json:"kind"`
	Region   *string `json:"region"`
}

func newAppRegistryLoginResource() resource.Resource { return &appRegistryLoginResource{} }

func (r *appRegistryLoginResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_app_registry_login"
}

func (r *appRegistryLoginResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	keep := []planmodifier.String{stringplanmodifier.UseStateForUnknown()}
	resp.Schema = schema.Schema{
		Description: "The login an image service pulls its image with, from a private registry (one a service). roll seals its password and never answers it: password_wo is write-only (Terraform 1.11+), never in the plan or the state, and a change made to it elsewhere isn't seen.",
		Attributes: map[string]schema.Attribute{
			"id":       schema.StringAttribute{Computed: true, PlanModifiers: keep, Description: "The service's id."},
			"service":  schema.StringAttribute{Required: true, PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()}, Description: "An image service, by id (`roll_app_service.web.id`)."},
			"kind":     schema.StringAttribute{Optional: true, Computed: true, Default: stringdefault.StaticString("basic"), Validators: []validator.String{stringvalidator.OneOf("basic", "ecr")}, Description: "basic (a username and password; the default) or ecr (an AWS access key, traded for ECR's 12-hour token at each pull that needs one)."},
			"server":   schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: keep, Description: "basic: the registry, which must be the one the image is pulled from (that one, or Docker Hub's, when left out)."},
			"username": schema.StringAttribute{Required: true, Description: "basic: its username. ecr: the access key's id."},
			"region":   schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: keep, Description: "ecr: the registry's region (read from its host when left out; another is refused)."},
			"password_wo": schema.StringAttribute{Required: true, Sensitive: true, WriteOnly: true, Description: "basic: its password or token. ecr: the secret access key. Write-only: sent with every change to the login, sealed by roll and never read back. " +
				"Change password_wo_version to send a new one."},
			"password_wo_version": schema.Int64Attribute{Optional: true, Description: "Bump it to send password_wo again (Terraform can't see a write-only value change). Set for the first time after an import, it sends the file's login."},
		},
	}
}

func (r *appRegistryLoginResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	r.c = configure(req)
}

// ValidateConfig: server is a basic login's, region an ECR one's.
func (r *appRegistryLoginResource) ValidateConfig(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	var m appRegistryLoginModel
	resp.Diagnostics.Append(req.Config.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() || m.Kind.IsUnknown() {
		return
	}
	checkRegistryKind(&resp.Diagnostics, path.Empty(), m.Kind, m.Server, m.Region)
}

// checkRegistryKind: server is a basic login's, region an ECR one's (`at` the login's attribute).
func checkRegistryKind(d *diag.Diagnostics, at path.Path, kind, server, region types.String) {
	ecr := kind.ValueString() == "ecr"
	if ecr && !server.IsNull() {
		d.AddAttributeError(at.AtName("server"), "server on an ecr login", "an ECR login's registry is the image's own")
	}
	if !ecr && !region.IsNull() {
		d.AddAttributeError(at.AtName("region"), "region on a basic login", "region is an ecr login's")
	}
}

// registryBody is `PUT …/registry`'s body (and a service create's `registry`).
func registryBody(kind, server, username, password, region types.String) map[string]any {
	if kind.ValueString() == "ecr" {
		body := map[string]any{"kind": "ecr", "access_key_id": username.ValueString(), "secret_access_key": password.ValueString()}
		if given(region) {
			body["region"] = region.ValueString()
		}
		return body
	}
	body := map[string]any{"username": username.ValueString(), "password": password.ValueString()}
	if given(server) {
		body["server"] = server.ValueString()
	}
	return body
}

func (m *appRegistryLoginModel) fill(g *appRegistry) {
	m.ID = m.Service
	m.Server, m.Username, m.Region = types.StringValue(g.Server), types.StringValue(g.Username), types.StringPointerValue(g.Region)
	m.Kind = types.StringValue("basic")
	if g.Kind != nil {
		m.Kind = types.StringValue(*g.Kind)
	}
	m.PasswordWO = types.StringNull()
}

// put sends the whole login, its password from the configuration (write-only): the API takes
// none without one.
func (r *appRegistryLoginResource) put(ctx context.Context, m, cfg *appRegistryLoginModel, d *diag.Diagnostics) {
	body := registryBody(m.Kind, cfg.Server, m.Username, cfg.PasswordWO, cfg.Region)
	var s struct {
		Registry *appRegistry `json:"registry"`
	}
	if err := r.c.call(ctx, http.MethodPut, appService(m.Service.ValueString())+"/registry", body, &s); err != nil {
		d.AddError("setting the registry login", err.Error())
		return
	}
	if s.Registry == nil {
		d.AddError("setting the registry login", "roll answered the service without one")
		return
	}
	m.fill(s.Registry)
}

func (r *appRegistryLoginResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m, cfg appRegistryLoginModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if r.put(ctx, &m, &cfg, &resp.Diagnostics); !resp.Diagnostics.HasError() {
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

// Read: the login as roll has it; gone (removed elsewhere, or the image moved to another
// registry) is gone from the state too.
func (r *appRegistryLoginResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m appRegistryLoginModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	var s struct {
		Registry *appRegistry `json:"registry"`
	}
	if err := r.c.call(ctx, http.MethodGet, appService(m.Service.ValueString()), nil, &s); notFound(err) || (err == nil && s.Registry == nil) {
		resp.State.RemoveResource(ctx)
		return
	} else if err != nil {
		resp.Diagnostics.AddError("reading the registry login", err.Error())
		return
	}
	m.fill(s.Registry)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *appRegistryLoginResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m, cfg appRegistryLoginModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if r.put(ctx, &m, &cfg, &resp.Diagnostics); !resp.Diagnostics.HasError() {
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

func (r *appRegistryLoginResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m appRegistryLoginModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if err := r.c.call(ctx, http.MethodDelete, appService(m.Service.ValueString())+"/registry", nil, nil); err != nil && !notFound(err) {
		resp.Diagnostics.AddError("removing the registry login", err.Error())
	}
}

// ImportState takes the service's id. The password isn't read back: the first apply after it
// with a password_wo_version sends the file's login.
func (r *appRegistryLoginResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importParts(ctx, req, resp, "svc_…", "service")
}

// ── roll_app_deploy_hook ──

type appDeployHookResource struct{ c *client }

type appDeployHookModel struct {
	ID          types.String `tfsdk:"id"`
	Service     types.String `tfsdk:"service"`
	Environment types.String `tfsdk:"environment"`
	Rotation    types.Int64  `tfsdk:"rotation"`
	URL         types.String `tfsdk:"url"`
}

func newAppDeployHookResource() resource.Resource { return &appDeployHookResource{} }

func (r *appDeployHookResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_app_deploy_hook"
}

func (r *appDeployHookResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	replace := []planmodifier.String{stringplanmodifier.RequiresReplace()}
	resp.Schema = schema.Schema{
		Description: "An environment's deploy hook (one an environment): a secret URL that deploys it when it's POSTed to, for CI or a registry's or repository's webhook, with no API token. Making one needs admin on the project's apps.",
		Attributes: map[string]schema.Attribute{
			"id":          schema.StringAttribute{Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}, Description: "`svc_…/<environment>`."},
			"service":     schema.StringAttribute{Required: true, PlanModifiers: replace, Description: "svc_…"},
			"environment": schema.StringAttribute{Optional: true, Computed: true, Default: stringdefault.StaticString("production"), PlanModifiers: replace},
			"rotation":    schema.Int64Attribute{Optional: true, Description: "Change it to make a new URL in place: the old one stops working at once."},
			"url": schema.StringAttribute{Computed: true, Sensitive: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()},
				Description: "The hook: the URL is the credential. roll shows it once, when it's made, so it's kept in the state (sensitive) from that answer and never read back. Not imported: change rotation to have a new one in the state."},
		},
	}
}

func (r *appDeployHookResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	r.c = configure(req)
}

// ModifyPlan: a new rotation is a new URL.
func (r *appDeployHookResource) ModifyPlan(ctx context.Context, req resource.ModifyPlanRequest, resp *resource.ModifyPlanResponse) {
	if req.State.Raw.IsNull() || req.Plan.Raw.IsNull() {
		return
	}
	var plan, state appDeployHookModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if !resp.Diagnostics.HasError() && !plan.Rotation.Equal(state.Rotation) {
		resp.Diagnostics.Append(resp.Plan.SetAttribute(ctx, path.Root("url"), types.StringUnknown())...)
	}
}

func (m *appDeployHookModel) path() string {
	return appEnv(m.Service.ValueString(), m.Environment.ValueString()) + "/hook"
}

// make makes a new hook, the environment's only one: its URL is in this answer and no other.
func (r *appDeployHookResource) make(ctx context.Context, m *appDeployHookModel, d *diag.Diagnostics) {
	var made struct {
		Path string `json:"path"`
	}
	if err := r.c.call(ctx, http.MethodPost, m.path(), nil, &made); err != nil {
		d.AddError("making the deploy hook", err.Error())
		return
	}
	if !strings.HasPrefix(made.Path, "/v1/apps/hooks/") {
		d.AddError("making the deploy hook", "roll's answer had no hook in it")
		return
	}
	m.ID = types.StringValue(m.Service.ValueString() + "/" + m.Environment.ValueString())
	m.URL = types.StringValue(r.c.api + made.Path)
}

func (r *appDeployHookResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m appDeployHookModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if r.make(ctx, &m, &resp.Diagnostics); !resp.Diagnostics.HasError() {
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

// Read: whether the environment still has a hook (a leaked one is revoked by roll). Its URL is
// the state's.
func (r *appDeployHookResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m appDeployHookModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	var e struct {
		Hook bool `json:"hook"`
	}
	if err := r.c.call(ctx, http.MethodGet, appEnv(m.Service.ValueString(), m.Environment.ValueString()), nil, &e); notFound(err) || (err == nil && !e.Hook) {
		resp.State.RemoveResource(ctx)
		return
	} else if err != nil {
		resp.Diagnostics.AddError("reading the deploy hook", err.Error())
		return
	}
	m.ID = types.StringValue(m.Service.ValueString() + "/" + m.Environment.ValueString())
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

// Update: only rotation changes in place, and a new one makes a new hook.
func (r *appDeployHookResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m, state appDeployHookModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if m.Rotation.Equal(state.Rotation) {
		m.URL = state.URL
	} else if r.make(ctx, &m, &resp.Diagnostics); resp.Diagnostics.HasError() {
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *appDeployHookResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m appDeployHookModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if err := r.c.call(ctx, http.MethodDelete, m.path(), nil, nil); err != nil && !notFound(err) {
		resp.Diagnostics.AddError("removing the deploy hook", err.Error())
	}
}

// ImportState takes `svc_…/<environment>`, without its URL (roll never shows it again).
func (r *appDeployHookResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importParts(ctx, req, resp, "svc_…/<environment>", "service", "environment")
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), req.ID)...)
}
