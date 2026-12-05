package provider

import (
	"context"
	"net/http"
	"net/url"
	"strings"

	"github.com/hashicorp/terraform-plugin-framework-validators/int64validator"
	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/listdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// roll_mcp_upstream: another MCP server roll's gateway fronts (docs/mcp.md, "Upstreams"),
// /v1/mcp/upstreams, a stdio server roll runs on roll apps, or an MCP server deployed as a roll
// apps service of its project (reached privately). roll changes only an upstream's
// limits and what a stdio server runs after it's registered, so everything else replaces it (its
// pins go with it). Its pins, curation, hook, recording and mask are mcp_gateway.go's resources.
type mcpUpstreamResource struct{ c *client }

type mcpUpstreamModel struct {
	ID                  types.String `tfsdk:"id"`
	Name                types.String `tfsdk:"name"`
	URL                 types.String `tfsdk:"url"`
	Origin              types.String `tfsdk:"origin"`
	Auth                types.String `tfsdk:"auth"`
	Project             types.String `tfsdk:"project"`
	CredentialWO        types.String `tfsdk:"credential_wo"`
	CredentialWOVersion types.Int64  `tfsdk:"credential_wo_version"`
	CredentialHeader    types.String `tfsdk:"credential_header"`
	CredentialScheme    types.String `tfsdk:"credential_scheme"`
	CallsPerMinute      types.Int64  `tfsdk:"calls_per_minute"`
	PerCallerPerMinute  types.Int64  `tfsdk:"per_caller_per_minute"`
	Stdio               *stdioModel  `tfsdk:"stdio"`
	Service             types.String `tfsdk:"service"`
	ServicePath         types.String `tfsdk:"service_path"`
}

// A stdio server roll runs on roll apps in the upstream's project (docs/mcp.md, "stdio servers").
type stdioModel struct {
	Image   types.String `tfsdk:"image"`
	Package types.String `tfsdk:"package"`
	Args    types.List   `tfsdk:"args"`
	Env     types.String `tfsdk:"env"`
	Hosts   types.List   `tfsdk:"hosts"`
	Service types.String `tfsdk:"service"`
}

func (s *stdioModel) body() map[string]any {
	strs := func(l types.List) []string {
		out := []string{}
		for _, v := range l.Elements() {
			if t, ok := v.(types.String); ok {
				out = append(out, t.ValueString())
			}
		}
		return out
	}
	b := map[string]any{"args": strs(s.Args), "hosts": strs(s.Hosts)}
	if !s.Image.IsNull() {
		b["image"] = s.Image.ValueString()
	}
	if !s.Package.IsNull() {
		b["package"] = s.Package.ValueString()
	}
	if !s.Env.IsNull() {
		b["env"] = s.Env.ValueString()
	}
	return b
}

// same: what runs is the same (the service roll made aside).
func (s *stdioModel) same(o *stdioModel) bool {
	if s == nil || o == nil {
		return s == o
	}
	return s.Image.Equal(o.Image) && s.Package.Equal(o.Package) && s.Args.Equal(o.Args) && s.Env.Equal(o.Env) && s.Hosts.Equal(o.Hosts)
}

func newMcpUpstreamResource() resource.Resource { return &mcpUpstreamResource{} }

func (r *mcpUpstreamResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_mcp_upstream"
}

// sameOrigin: whether a URL is at an origin as roll answers it (scheme, host and a port that
// isn't the scheme's own).
func sameOrigin(rawURL, origin string) bool {
	of := func(s string) string {
		u, err := url.Parse(strings.TrimSpace(s))
		if err != nil || u.Host == "" {
			return ""
		}
		port := u.Port()
		if (u.Scheme == "https" && port == "443") || (u.Scheme == "http" && port == "80") {
			port = ""
		}
		return strings.ToLower(u.Scheme + "://" + u.Hostname() + ":" + port)
	}
	a := of(rawURL)
	return a != "" && a == of(origin)
}

// replaceUnlessAtOrigin: roll answers a URL's origin alone, so an imported one has no URL in the
// state; the configuration's is taken as roll's when it's at the origin the state has, and
// replaces it otherwise (as any other change of it does).
func replaceUnlessAtOrigin(desc string) planmodifier.String {
	return stringplanmodifier.RequiresReplaceIf(func(ctx context.Context, req planmodifier.StringRequest, resp *stringplanmodifier.RequiresReplaceIfFuncResponse) {
		var origin types.String
		req.State.GetAttribute(ctx, path.Root("origin"), &origin)
		resp.RequiresReplace = !req.StateValue.IsNull() || !sameOrigin(req.PlanValue.ValueString(), origin.ValueString())
	}, desc, desc)
}

func (r *mcpUpstreamResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	replace := []planmodifier.String{stringplanmodifier.RequiresReplace()}
	// roll never answers a URL, so an imported upstream has none in the state: the configuration's
	// is taken as roll's when it's at the origin roll shows, and replaces the upstream otherwise.
	urlMoves := replaceUnlessAtOrigin("A new URL registers the upstream again.")
	limit := func(desc string) schema.Int64Attribute {
		return schema.Int64Attribute{Optional: true, Description: desc, Validators: []validator.Int64{int64validator.Between(1, 100000)}}
	}
	resp.Schema = schema.Schema{
		Description: "Another MCP server behind roll's gateway (docs/mcp.md): agents connected to roll list its pinned tools beside roll's, and roll decides, records and limits every call. Registered with the operator's token (a token with admin on mcp registers one without a credential), or in a project with a token of one of its admins. Its limits, and what a stdio server runs, change in place; a new name, URL, auth, project or credential registers it again, and its pins go with the old one. Registering offers nothing yet: a person reviews what it lists and pins it by hash (roll_mcp_upstream_pins, the dashboard, or roll mcp upstream review), and roll_mcp_tool_curation says how each pinned tool is offered.",
		Attributes: map[string]schema.Attribute{
			"id":   schema.StringAttribute{Computed: true, Description: "The upstream's id (mcpu_…), what a rule names.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"name": schema.StringAttribute{Required: true, PlanModifiers: replace, Description: "1 to 32 lowercase letters, digits and -: its tools are listed as <name>__<tool>."},
			"service": schema.StringAttribute{Optional: true, PlanModifiers: replace,
				Description: "An MCP server deployed as a roll apps service of project (svc_…), instead of a url: roll reaches it privately through roll apps, so it needs no public address. Only a service its project stands for, checked at every request; registering it with a token also takes read on that apps service."},
			"service_path": schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: append(replace, stringplanmodifier.UseStateForUnknown()),
				Description: "With service: the path its MCP endpoint is on (/mcp when left out)."},
			"url":    schema.StringAttribute{Optional: true, Sensitive: true, PlanModifiers: []planmodifier.String{urlMoves}, Description: "Its MCP endpoint (https); none for a stdio server or a service. Sensitive, so plans and diffs don't show it (origin does). Kept in the state, which roll's own answers never do: a hosted server's URL with a key in its path makes the state as private as that key."},
			"origin": schema.StringAttribute{Computed: true, Description: "The URL's scheme, host and port, as roll answers it.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"auth": schema.StringAttribute{Optional: true, Computed: true, Default: stringdefault.StaticString("shared"), PlanModifiers: replace, Validators: []validator.String{stringvalidator.OneOf("shared", "oauth")},
				Description: "shared (the default): one credential of the operator's, or none. oauth: each person signs in there with their own account (roll finds its authorization server and registers itself; a client registered by hand isn't in Terraform yet)."},
			"project": schema.StringAttribute{Optional: true, PlanModifiers: replace,
				Description: "The workspace project it's at home in (prj_…): the project's members reach it as their roles there allow, and its admins review and manage it. Left out, it's the whole deployment's. roll doesn't move an upstream between projects, so a new project registers it again."},
			"credential_wo": writeOnly("credential_wo", "What roll sends it as the credential (an API key, a token): write-only (Terraform 1.11+), sealed by roll, never read back, never in the plan or the state. The operator's token only. Not with auth = \"oauth\"."),
			"credential_wo_version": schema.Int64Attribute{Optional: true, PlanModifiers: []planmodifier.Int64{int64planmodifier.RequiresReplace()},
				Description: "Bump it to register the upstream again with a new credential_wo (roll has no way to change one in place, so its pins are reviewed again)."},
			"credential_header":     schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: append(replace, stringplanmodifier.UseStateForUnknown()), Description: "The header the credential goes in (Authorization when left out; \"\" in the state when there's no credential)."},
			"credential_scheme":     schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: append(replace, stringplanmodifier.UseStateForUnknown()), Description: "The word before the credential in that header (Bearer in Authorization when left out; \"\" for none)."},
			"calls_per_minute":      limit("How many calls of its tools roll lets through a minute, across every caller (no limit when left out)."),
			"per_caller_per_minute": limit("How many a minute for each caller: a token, or a person on an oauth upstream (no limit when left out)."),
			"stdio": schema.SingleNestedAttribute{Optional: true,
				Description: "A stdio server roll runs on roll apps in project, instead of a url (docs/mcp.md, \"stdio servers\"): an image pinned by digest or a package at an exact version, its arguments, the variable credential_wo goes in, and the hosts it may reach. What runs, its arguments and hosts change in place (roll deploys it again, and a tool whose definition then changes is held until it's reviewed); a new env registers it again. Registering one with a token also takes deploy on roll apps' production in the project.",
				Attributes: map[string]schema.Attribute{
					"image":   schema.StringAttribute{Optional: true, Validators: []validator.String{stringvalidator.ExactlyOneOf(path.MatchRelative().AtParent().AtName("package"))}, Description: "A container image pinned by digest (name@sha256:…); args is then its whole command."},
					"package": schema.StringAttribute{Optional: true, Description: "npm:<name>@<version> (run with npx) or pypi:<name>==<version> (uvx), an exact version."},
					"args": schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType, Default: listdefault.StaticValue(types.ListValueMust(types.StringType, []attr.Value{})),
						Description: "Its arguments, in order (no key in them: that goes in credential_wo)."},
					"env": schema.StringAttribute{Optional: true, PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()}, Description: "The environment variable credential_wo goes in (A-Z, 0-9 and _)."},
					"hosts": schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType, Default: listdefault.StaticValue(types.ListValueMust(types.StringType, []attr.Value{})),
						Description: "The hosts it may reach (`*.` for subdomains); it reaches nothing else."},
					"service": schema.StringAttribute{Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}, Description: "The roll apps service it runs as (mcp-<name>)."},
				}},
		},
	}
}

func (r *mcpUpstreamResource) ValidateConfig(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	var m mcpUpstreamModel
	if req.Config.Get(ctx, &m).HasError() {
		return
	}
	versionGoesWith(&resp.Diagnostics, "credential_wo", m.CredentialWO, m.CredentialWOVersion)
	if m.Stdio == nil && m.URL.IsNull() && m.Service.IsNull() {
		resp.Diagnostics.AddAttributeError(path.Root("url"), "where is it?", "set url (its MCP endpoint), service (a roll apps service of project), or stdio (a server roll runs on roll apps).")
	}
	if !m.ServicePath.IsNull() && m.Service.IsNull() {
		resp.Diagnostics.AddAttributeError(path.Root("service_path"), "service_path goes with service", "a url holds its own path.")
	}
	if !m.Service.IsNull() {
		if !m.URL.IsNull() || m.Stdio != nil {
			resp.Diagnostics.AddAttributeError(path.Root("service"), "an upstream is one of url, service or stdio", "drop url and stdio.")
		}
		if m.Project.IsNull() {
			resp.Diagnostics.AddAttributeError(path.Root("project"), "a service upstream is its project's", "set project to the service's project.")
		}
		if m.Auth.ValueString() == "oauth" {
			resp.Diagnostics.AddAttributeError(path.Root("auth"), "a service upstream is shared", "roll reaches it privately with its project's credential: drop auth.")
		}
	}
	if m.Stdio != nil {
		if !m.URL.IsNull() {
			resp.Diagnostics.AddAttributeError(path.Root("url"), "a stdio server has no url", "roll runs it on roll apps: drop url.")
		}
		if m.Project.IsNull() {
			resp.Diagnostics.AddAttributeError(path.Root("project"), "a stdio server runs in a project", "set project: roll runs it on roll apps there.")
		}
		if !m.CredentialHeader.IsNull() || !m.CredentialScheme.IsNull() {
			resp.Diagnostics.AddAttributeError(path.Root("credential_header"), "a stdio server's credential is an environment variable", "drop credential_header and credential_scheme, and name the variable in stdio.env.")
		}
		if !m.CredentialWO.IsNull() && m.Stdio.Env.IsNull() {
			resp.Diagnostics.AddAttributeError(path.Root("stdio").AtName("env"), "where does the credential go?", "name the environment variable credential_wo goes in (stdio.env).")
		}
	}
	credential := !m.CredentialWO.IsNull() || !m.CredentialHeader.IsNull() || !m.CredentialScheme.IsNull()
	if m.Auth.ValueString() == "oauth" && credential {
		resp.Diagnostics.AddAttributeError(path.Root("auth"), "an oauth upstream has no credential of the operator's", "each person signs in with their own account: drop credential_wo, credential_header and credential_scheme.")
	}
	if m.Stdio == nil && m.CredentialWO.IsNull() && (!m.CredentialHeader.IsNull() || !m.CredentialScheme.IsNull()) {
		resp.Diagnostics.AddAttributeError(path.Root("credential_wo"), "a header with no credential", "credential_header and credential_scheme say where credential_wo goes: set it, or drop them.")
	}
}

func (r *mcpUpstreamResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	if c, ok := req.ProviderData.(*client); ok {
		r.c = c
	}
}

func (r *mcpUpstreamResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), req.ID)...)
}

// The upstream as roll answers it: never its URL's path, never a credential's value.
type upstreamJSON struct {
	ID         string  `json:"id"`
	Name       string  `json:"name"`
	Origin     string  `json:"origin"`
	Auth       string  `json:"auth"`
	Project    *string `json:"project"`
	Credential *struct {
		Header string  `json:"header"`
		Scheme *string `json:"scheme"`
	} `json:"credential"`
	Limits struct {
		CallsPerMinute     *int64 `json:"calls_per_minute"`
		PerCallerPerMinute *int64 `json:"per_caller_per_minute"`
	} `json:"limits"`
	Stdio *struct {
		Image   *string  `json:"image"`
		Package *string  `json:"package"`
		Args    []string `json:"args"`
		Env     *string  `json:"env"`
		Hosts   []string `json:"hosts"`
		Service string   `json:"service"`
	} `json:"stdio"`
	Service *struct {
		ID   string `json:"id"`
		Path string `json:"path"`
	} `json:"service"`
	Hook *struct {
		Origin string `json:"origin"`
	} `json:"hook"`
	Recording *struct {
		RetentionDays int64 `json:"retention_days"`
	} `json:"recording"`
	Mask []string `json:"mask"`
}

func (m *mcpUpstreamModel) fill(u *upstreamJSON) {
	m.ID, m.Name, m.Origin, m.Auth = types.StringValue(u.ID), types.StringValue(u.Name), types.StringValue(u.Origin), types.StringValue(u.Auth)
	// Never null, so a plan knows them from the state: "" is none (no credential, or no scheme).
	m.CredentialHeader, m.CredentialScheme = types.StringValue(""), types.StringValue("")
	if c := u.Credential; c != nil {
		m.CredentialHeader = types.StringValue(c.Header)
		if c.Scheme != nil {
			m.CredentialScheme = types.StringValue(*c.Scheme)
		}
	}
	m.CallsPerMinute, m.PerCallerPerMinute = types.Int64PointerValue(u.Limits.CallsPerMinute), types.Int64PointerValue(u.Limits.PerCallerPerMinute)
	m.CredentialWO = types.StringNull()
	m.Stdio = nil
	if s := u.Stdio; s != nil {
		list := func(v []string) types.List {
			els := []attr.Value{}
			for _, x := range v {
				els = append(els, types.StringValue(x))
			}
			return types.ListValueMust(types.StringType, els)
		}
		m.Stdio = &stdioModel{Image: types.StringPointerValue(s.Image), Package: types.StringPointerValue(s.Package), Args: list(s.Args), Env: types.StringPointerValue(s.Env), Hosts: list(s.Hosts), Service: types.StringValue(s.Service)}
		// A stdio server's credential is its variable's: no header, no scheme.
		m.CredentialHeader, m.CredentialScheme = types.StringNull(), types.StringNull()
	}
	m.Service, m.ServicePath = types.StringNull(), types.StringNull()
	if s := u.Service; s != nil {
		m.Service, m.ServicePath = types.StringValue(s.ID), types.StringValue(s.Path)
	}
	// roll answers none while its project is deleted (restorable): it stays the state's then, so
	// the plan doesn't register it again elsewhere. Another project (its home moved) replaces it.
	if u.Project != nil || m.Project.IsUnknown() {
		m.Project = types.StringPointerValue(u.Project)
	}
}

const upstreamOwner = "upstreams are registered with the operator's token (ROLL_TOKEN) or one with admin on mcp (in a project: one of its admins'), and a credential is set only with the operator's token"

func limitsBody(m *mcpUpstreamModel) map[string]any {
	return map[string]any{"calls_per_minute": int64OrNil(m.CallsPerMinute), "per_caller_per_minute": int64OrNil(m.PerCallerPerMinute)}
}

func (r *mcpUpstreamResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m mcpUpstreamModel
	var credential types.String
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	// Write-only: in the configuration alone.
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("credential_wo"), &credential)...)
	if resp.Diagnostics.HasError() {
		return
	}
	body := map[string]any{"name": m.Name.ValueString(), "auth": m.Auth.ValueString()}
	switch {
	case m.Stdio != nil:
		body["stdio"] = m.Stdio.body()
	case !m.Service.IsNull():
		body["service"] = m.Service.ValueString()
		if !m.ServicePath.IsNull() && !m.ServicePath.IsUnknown() {
			body["path"] = m.ServicePath.ValueString()
		}
	default:
		body["url"] = m.URL.ValueString()
	}
	if !m.Project.IsNull() {
		body["project"] = m.Project.ValueString()
	}
	if m.Stdio != nil && !credential.IsNull() {
		body["credential"] = map[string]any{"value": credential.ValueString()}
	} else if !credential.IsNull() {
		c := map[string]any{"value": credential.ValueString()}
		if !m.CredentialHeader.IsNull() && !m.CredentialHeader.IsUnknown() {
			c["header"] = m.CredentialHeader.ValueString()
		}
		if !m.CredentialScheme.IsNull() && !m.CredentialScheme.IsUnknown() {
			c["scheme"] = m.CredentialScheme.ValueString()
		}
		body["credential"] = c
	}
	if !m.CallsPerMinute.IsNull() || !m.PerCallerPerMinute.IsNull() {
		body["limits"] = limitsBody(&m)
	}
	var made upstreamJSON
	if err := r.c.call(ctx, http.MethodPost, "/v1/mcp/upstreams", body, &made); err != nil {
		accessDenied(&resp.Diagnostics, "registering the upstream", upstreamOwner, err)
		return
	}
	m.fill(&made)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

// find is the upstream with this id from roll's list, which asks nothing of the upstream itself
// (nil: there's none).
func (r *mcpUpstreamResource) find(ctx context.Context, id string) (*upstreamJSON, error) {
	var all []upstreamJSON
	if err := r.c.call(ctx, http.MethodGet, "/v1/mcp/upstreams", nil, &all); err != nil {
		return nil, err
	}
	for i := range all {
		if all[i].ID == id {
			return &all[i], nil
		}
	}
	return nil, nil
}

func (r *mcpUpstreamResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m mcpUpstreamModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	u, err := r.find(ctx, m.ID.ValueString())
	if err != nil {
		accessDenied(&resp.Diagnostics, "reading the upstream", upstreamOwner, err)
		return
	}
	if u == nil {
		resp.State.RemoveResource(ctx)
		return
	}
	m.fill(u)
	// A URL that left its origin was changed elsewhere: registered again from the configuration.
	if !m.URL.IsNull() && !sameOrigin(m.URL.ValueString(), u.Origin) {
		m.URL = types.StringNull()
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

// Update changes its limits, the one thing roll changes in place (and takes an imported
// upstream's URL from the configuration, which the plan checked against its origin).
func (r *mcpUpstreamResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state mcpUpstreamModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	u, err := r.find(ctx, state.ID.ValueString())
	if err == nil && u == nil {
		err = &apiError{status: http.StatusNotFound, message: "no upstream " + state.ID.ValueString()}
	}
	change := map[string]any{}
	if !plan.CallsPerMinute.Equal(state.CallsPerMinute) || !plan.PerCallerPerMinute.Equal(state.PerCallerPerMinute) {
		change["limits"] = limitsBody(&plan)
	}
	// What a stdio server runs: deployed again, in place.
	if plan.Stdio != nil && !plan.Stdio.same(state.Stdio) {
		change["stdio"] = plan.Stdio.body()
	}
	if err == nil && len(change) > 0 {
		u = &upstreamJSON{}
		err = r.c.call(ctx, http.MethodPatch, "/v1/mcp/upstreams/"+url.PathEscape(state.ID.ValueString()), change, u)
	}
	if err != nil {
		accessDenied(&resp.Diagnostics, "changing the upstream", upstreamOwner, err)
		return
	}
	version := plan.CredentialWOVersion
	plan.fill(u)
	plan.CredentialWOVersion = version
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *mcpUpstreamResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m mcpUpstreamModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if err := r.c.call(ctx, http.MethodDelete, "/v1/mcp/upstreams/"+url.PathEscape(m.ID.ValueString()), nil, nil); err != nil && !notFound(err) {
		accessDenied(&resp.Diagnostics, "removing the upstream", upstreamOwner, err)
	}
}
