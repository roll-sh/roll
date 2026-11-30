package provider

import (
	"context"
	"net"
	"net/http"
	"net/url"
	"strings"

	"github.com/hashicorp/terraform-plugin-framework-validators/mapvalidator"
	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/boolplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/listdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/tfsdk"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// roll apps' log drains as code (docs/apps/http-api.md, `…/projects/{project}/drains`): where a
// project's logs go.

// ── roll_app_log_drain ──

type appLogDrainResource struct{ c *client }

type appLogDrainModel struct {
	ID               types.String `tfsdk:"id"`
	Project          types.String `tfsdk:"project"`
	URL              types.String `tfsdk:"url"`
	URLWO            types.String `tfsdk:"url_wo"`
	URLWOVersion     types.Int64  `tfsdk:"url_wo_version"`
	Format           types.String `tfsdk:"format"`
	HeadersWO        types.Map    `tfsdk:"headers_wo"`
	HeadersWOVersion types.Int64  `tfsdk:"headers_wo_version"`
	Bucket           types.String `tfsdk:"bucket"`
	Prefix           types.String `tfsdk:"prefix"`
	Search           types.String `tfsdk:"search"`
	Namespace        types.String `tfsdk:"namespace"`
	RetentionDays    types.Int64  `tfsdk:"retention_days"`
	Metrics          types.Bool   `tfsdk:"metrics"`
	Sources          types.List   `tfsdk:"sources"`
	Environments     types.List   `tfsdk:"environments"`
	Services         types.List   `tfsdk:"services"`
	Previews         types.Bool   `tfsdk:"previews"`
	Host             types.String `tfsdk:"host"`
	Stream           types.String `tfsdk:"stream"`
	Secret           types.String `tfsdk:"secret"`
}

// The API's LogDrain: never its URL or its headers' values.
type appLogDrain struct {
	ID           string   `json:"id"`
	Project      string   `json:"project"`
	Host         string   `json:"host"`
	Format       string   `json:"format"`
	Sources      []string `json:"sources"`
	Environments []string `json:"environments"`
	Services     []string `json:"services"`
	Previews     bool     `json:"previews"`
	Metrics      bool     `json:"metrics"`
	Stream       string   `json:"stream"`
	Secret       string   `json:"secret"`
}

// A drain's target is never answered, so an imported drain's state has none of it. `madeHere`
// tells the two apart: a drain this provider made has one of url, url_wo_version, bucket and
// search.
func madeHere(ctx context.Context, state tfsdk.State) bool {
	if state.Raw.IsNull() {
		return false
	}
	for _, k := range []string{"url", "url_wo_version", "bucket", "search"} {
		var v attr.Value
		if d := state.GetAttribute(ctx, path.Root(k), &v); !d.HasError() && v != nil && !v.IsNull() {
			return true
		}
	}
	return false
}

// newTarget: a new value is a new drain (the API changes no target in place), except on an
// imported one, whose target the configuration states for the first time. A URL's rules are
// ModifyPlan's.
type newTarget struct{}

func (newTarget) Description(context.Context) string {
	return "A new value makes the drain again; after an import, the configuration's is taken as it is."
}

func (m newTarget) MarkdownDescription(ctx context.Context) string { return m.Description(ctx) }

func (newTarget) PlanModifyString(ctx context.Context, req planmodifier.StringRequest, resp *planmodifier.StringResponse) {
	resp.RequiresReplace = !req.PlanValue.Equal(req.StateValue) && madeHere(ctx, req.State)
}

func (newTarget) PlanModifyInt64(ctx context.Context, req planmodifier.Int64Request, resp *planmodifier.Int64Response) {
	resp.RequiresReplace = !req.PlanValue.Equal(req.StateValue) && madeHere(ctx, req.State)
}

// urlHost is a URL's host as roll answers one (`host`): lowercase, no port. Not ok for a host
// roll would write another way (an international name, an address not in its usual form), which
// nothing here can compare.
func urlHost(v types.String) (string, bool) {
	if v.IsNull() || v.IsUnknown() {
		return "", false
	}
	u, err := url.Parse(strings.TrimSpace(v.ValueString()))
	if err != nil || u.Hostname() == "" {
		return "", false
	}
	h := strings.ToLower(u.Hostname())
	if ip := net.ParseIP(h); ip != nil {
		return h, ip.String() == h
	}
	labels := strings.Split(strings.TrimSuffix(h, "."), ".")
	for _, c := range h {
		if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '-' || c == '.') {
			return "", false
		}
	}
	// A name ending in a number is read as an address.
	last := labels[len(labels)-1]
	return h, last != "" && (last[0] < '0' || last[0] > '9')
}

func newAppLogDrainResource() resource.Resource { return &appLogDrainResource{} }

func (r *appLogDrainResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_app_log_drain"
}

func (r *appLogDrainResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	keep := []planmodifier.String{stringplanmodifier.UseStateForUnknown()}
	target := []planmodifier.String{newTarget{}}
	list := func(of ...string) types.List { return strings2list(of) }
	resp.Schema = schema.Schema{
		// 1: `headers` (kept in the state) became headers_wo, and a URL with a login in it url_wo.
		Version: 1,
		Description: "A project's log drain: where its services' logs go (an HTTPS endpoint, an OTLP collector, syslog over TLS, an S3 bucket, a roll storage bucket or a roll search cluster). At most five a project. " +
			"roll seals its URL and its headers and never answers them. Its headers, and a URL that carries a credential, are write-only (headers_wo, url_wo; Terraform 1.11+): never in the plan or the state. A change made to either elsewhere isn't seen.",
		Attributes: map[string]schema.Attribute{
			"id":      schema.StringAttribute{Computed: true, PlanModifiers: keep},
			"project": schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: append([]planmodifier.String{stringplanmodifier.RequiresReplace()}, keep...), Description: "prj_…; the provider's project when left out."},
			"url": schema.StringAttribute{Optional: true, Sensitive: true, Description: "Where it sends, when the URL carries no credential: `https://…` (a public host), `syslog+tls://host:port` for syslog, `https://<endpoint>/<bucket>[/<prefix>]` for s3. It's kept in the state as written (sensitive), and never read back; a new one is a new drain. " +
				"A URL with a login (`https://user:password@…`) is refused here, and one with a token in its path or query belongs in url_wo too. One of url, url_wo, bucket and search."},
			"url_wo":         writeOnly("url_wo", "Where it sends, when the URL carries a credential: write-only, so it's sent to roll (sealed there, only its host shown) and never in the plan or the state. A new URL is a new drain: change url_wo_version to make it again with this one."),
			"url_wo_version": schema.Int64Attribute{Optional: true, Description: "Bump it to make the drain again with a new url_wo (its id and its signing secret are new too). Set for the first time on an imported drain, it makes nothing again: the URL is taken as roll has it, checked only by its host. On one moved from url, the drain is made again unless url_wo is the URL that url had."},
			"format":         schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: append([]planmodifier.String{stringplanmodifier.RequiresReplace()}, keep...), Description: "With url or url_wo: ndjson (signed batches of lines, the default), otlp, syslog or s3. A new one is a new drain."},
			"headers_wo": schema.MapAttribute{Optional: true, Sensitive: true, WriteOnly: true, ElementType: types.StringType,
				Description: "Headers it's sent with (a vendor's API key; an s3 drain's `aws-access-key-id`, `aws-secret-access-key` and `aws-region`): at most 10. Write-only: sealed by roll, never read back, never in the plan or the state. Change headers_wo_version to send them again: they replace every header the drain has, in place.",
				Validators:  []validator.Map{mapvalidator.AlsoRequires(path.MatchRoot("headers_wo_version"))}},
			"headers_wo_version": schema.Int64Attribute{Optional: true, Description: "Bump it to send headers_wo again (in place). Any change to it sends them: setting it for the first time on an imported drain replaces the headers the drain came with, and taking it out with headers_wo removes them all."},
			"bucket":             schema.StringAttribute{Optional: true, PlanModifiers: target, Description: "Instead of a URL: a roll storage bucket on the project's canvas, written with a key roll makes for the drain. Not read back."},
			"prefix":             schema.StringAttribute{Optional: true, PlanModifiers: target, Description: "With bucket: the folder its objects go under. Not read back."},
			"search":             schema.StringAttribute{Optional: true, PlanModifiers: target, Description: "Instead of a URL: a roll search cluster on the project's canvas, appended to with a key roll makes for the drain. Not read back."},
			"namespace":          schema.StringAttribute{Optional: true, PlanModifiers: target, Description: "With search: the data stream is `logs-roll.apps-<namespace>` (random when left out; `stream` says). Not read back."},
			"retention_days":     schema.Int64Attribute{Optional: true, PlanModifiers: []planmodifier.Int64{newTarget{}}, Description: "With search: how long the stream keeps its lines, 1–3650 (30 when left out). Not read back."},
			"metrics": schema.BoolAttribute{Optional: true, Computed: true, PlanModifiers: []planmodifier.Bool{boolplanmodifier.UseStateForUnknown()},
				Description: "With search: each environment's finished minutes (requests, latency, CPU, memory, instances) and each instance's go to the cluster's metrics data stream `metrics-roll.apps.otel-<namespace>` too. On when left out of a new drain; changed in place. Turning it on for a drain made without it makes that stream (30 days) and a new key for the drain."},
			"sources":      schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType, Default: listdefault.StaticValue(list("runtime")), Description: "What it's sent: some of runtime (the default), http, build, audit, traces and metrics."},
			"environments": schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType, Default: listdefault.StaticValue(list()), Description: "Only these environments' (every one's when left out)."},
			"services":     schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType, Default: listdefault.StaticValue(list()), Validators: serviceIDs(), Description: "Only these services', by id (`roll_app_service.web.id`, not a name); every one's when left out."},
			"previews":     schema.BoolAttribute{Optional: true, Computed: true, Default: booldefault.StaticBool(false), Description: "Preview environments' too."},
			"host":         schema.StringAttribute{Computed: true, PlanModifiers: keep, Description: "Where it sends, by host."},
			"stream":       schema.StringAttribute{Computed: true, PlanModifiers: keep, Description: "A search drain's data stream (given when it's made)."},
			"secret":       schema.StringAttribute{Computed: true, Sensitive: true, PlanModifiers: keep, Description: "What an ndjson or otlp drain's batches are signed with (`X-Roll-Signature-256`): whoever receives them needs it, and roll gives it once, when the drain is made, so it's kept in the state (sensitive) from that answer. Not imported."},
		},
	}
}

func (r *appLogDrainResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	r.c = configure(req)
}

// ValidateConfig: one target, no login in a URL the state keeps, and headers only for a URL.
func (r *appLogDrainResource) ValidateConfig(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	var m appLogDrainModel
	resp.Diagnostics.Append(req.Config.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	n := 0
	for _, v := range []types.String{m.URL, m.URLWO, m.Bucket, m.Search} {
		if !v.IsNull() {
			n++
		}
	}
	if n != 1 {
		resp.Diagnostics.AddError("where does it send?", "set one of url, url_wo, bucket and search")
	}
	if u, err := url.Parse(strings.TrimSpace(m.URL.ValueString())); given(m.URL) && err == nil && u.User != nil {
		resp.Diagnostics.AddAttributeError(path.Root("url"), "a URL with a login in it", "url is kept in the state: a URL that carries a credential goes in url_wo (and url_wo_version), which isn't.")
	}
	if !m.Metrics.IsNull() && m.Search.IsNull() {
		resp.Diagnostics.AddAttributeError(path.Root("metrics"), "metrics without a search cluster", "metrics is a search drain's; any other drain takes \"metrics\" in sources")
	}
	if !m.HeadersWO.IsNull() && m.URL.IsNull() && m.URLWO.IsNull() {
		resp.Diagnostics.AddAttributeError(path.Root("headers_wo"), "headers without a URL", "a bucket's or a search cluster's drain is sent with a key roll makes for it")
	}
	versionGoesWith(&resp.Diagnostics, "url_wo", m.URLWO, m.URLWOVersion)
	versionGoesWith(&resp.Diagnostics, "headers_wo", m.HeadersWO, m.HeadersWOVersion)
}

// ModifyPlan decides when a URL is a new drain. One the state knows (url as written,
// url_wo by its version) that changes is, and so is a url_wo that isn't the url the state had (a
// write-only value is readable here). One stated for the first time on a drain that's there (an
// imported one, or one moving from url_wo to url) isn't: roll never answers a URL, so the file's
// is taken as it is, unless its host isn't the one roll answers.
func (r *appLogDrainResource) ModifyPlan(ctx context.Context, req resource.ModifyPlanRequest, resp *resource.ModifyPlanResponse) {
	if req.State.Raw.IsNull() || req.Plan.Raw.IsNull() {
		return
	}
	var plan, state, cfg appLogDrainModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}
	switch {
	case !state.URL.IsNull() && !plan.URL.IsNull() && !plan.URL.Equal(state.URL):
		resp.RequiresReplace = append(resp.RequiresReplace, path.Root("url"))
	case !state.URLWOVersion.IsNull() && !plan.URLWOVersion.IsNull() && !plan.URLWOVersion.Equal(state.URLWOVersion):
		resp.RequiresReplace = append(resp.RequiresReplace, path.Root("url_wo_version"))
	// Moved from url to url_wo: the state has the old URL, so another one (a token added to it,
	// on the same host) is seen, and the drain made again with it. `url` leaves the state, which
	// is the change Terraform replaces for.
	case !state.URL.IsNull() && plan.URL.IsNull() && cfg.URLWO.IsUnknown():
		resp.Diagnostics.AddAttributeWarning(path.Root("url_wo"), "url_wo isn't known yet", "The drain moves from url to url_wo, whose value isn't known while planning, so it can't be compared with the URL the drain has: the drain keeps that one. If url_wo is another URL, make the drain again (terraform apply -replace=…).")
	case !state.URL.IsNull() && plan.URL.IsNull() && given(cfg.URLWO) && strings.TrimSpace(cfg.URLWO.ValueString()) != strings.TrimSpace(state.URL.ValueString()):
		resp.RequiresReplace = append(resp.RequiresReplace, path.Root("url"))
	// Moved from url_wo to url: the old URL is in no state, so only its host is checked (below).
	case !state.URLWOVersion.IsNull() && state.URL.IsNull() && !plan.URL.IsNull():
		resp.Diagnostics.AddAttributeWarning(path.Root("url"), "the drain keeps the URL it has", "The drain moves from url_wo to url. roll never answers a drain's URL and the state never had url_wo, so the two can't be compared (only their hosts are): the drain keeps the URL it has. If url is another one, make the drain again (terraform apply -replace=…).")
	}
	stated := cfg.URL
	if stated.IsNull() {
		stated = cfg.URLWO
	}
	// Terraform replaces only for an attribute whose value changes, and a write-only URL has
	// none: `host`, which the new drain answers anyway.
	if host, ok := urlHost(stated); ok && state.Host.ValueString() != "" && host != strings.Trim(strings.ToLower(state.Host.ValueString()), "[]") {
		resp.Diagnostics.Append(resp.Plan.SetAttribute(ctx, path.Root("host"), types.StringUnknown())...)
		resp.RequiresReplace = append(resp.RequiresReplace, path.Root("host"))
	}
}

func (m *appLogDrainModel) base() string {
	return "/v1/apps/projects/" + url.PathEscape(m.Project.ValueString()) + "/drains"
}

// fill sets what the API answers; the target stays the configuration's, and what's write-only
// stays out.
func (m *appLogDrainModel) fill(d *appLogDrain) {
	m.ID, m.Project, m.Host, m.Format, m.Previews = types.StringValue(d.ID), types.StringValue(d.Project), types.StringValue(d.Host), types.StringValue(d.Format), types.BoolValue(d.Previews)
	m.Metrics = types.BoolValue(d.Metrics)
	m.Sources, m.Environments, m.Services = strings2list(d.Sources), strings2list(d.Environments), strings2list(d.Services)
	m.URLWO, m.HeadersWO = types.StringNull(), types.MapNull(types.StringType)
	for v, got := range map[*types.String]string{&m.Secret: d.Secret, &m.Stream: d.Stream} {
		if got != "" {
			*v = types.StringValue(got)
		} else if v.IsUnknown() || v.IsNull() {
			*v = types.StringValue("")
		}
	}
}

// headers is the body's headers, from the configuration (they're write-only): none as an empty
// object, which removes them.
func headers(configured types.Map) map[string]string {
	out := map[string]string{}
	for k, v := range configured.Elements() {
		if s, ok := v.(types.String); ok {
			out[k] = s.ValueString()
		}
	}
	return out
}

func (r *appLogDrainResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m, cfg appLogDrainModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}
	p, ok := project(r.c, m.Project)
	if !ok {
		resp.Diagnostics.AddError("no project", "set project on the resource or the provider")
		return
	}
	m.Project = types.StringValue(p)
	body := map[string]any{"previews": m.Previews.ValueBool()}
	for k, l := range map[string]types.List{"sources": m.Sources, "environments": m.Environments, "services": m.Services} {
		body[k] = list2strings(ctx, l, &resp.Diagnostics)
	}
	target := m.URL
	if !given(target) {
		target = cfg.URLWO
	}
	for k, v := range map[string]types.String{"url": target, "format": m.Format, "bucket": m.Bucket, "prefix": m.Prefix, "search": m.Search, "namespace": m.Namespace} {
		if given(v) {
			body[k] = v.ValueString()
		}
	}
	if givenInt(m.RetentionDays) {
		body["retention_days"] = m.RetentionDays.ValueInt64()
	}
	if !m.Metrics.IsNull() && !m.Metrics.IsUnknown() {
		body["metrics"] = m.Metrics.ValueBool()
	}
	if h := headers(cfg.HeadersWO); len(h) > 0 {
		body["headers"] = h
	}
	var d appLogDrain
	if err := r.c.call(ctx, http.MethodPost, m.base(), body, &d); err != nil {
		resp.Diagnostics.AddError("adding the log drain", err.Error())
		return
	}
	m.fill(&d)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *appLogDrainResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m appLogDrainModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	var all []appLogDrain
	if err := r.c.call(ctx, http.MethodGet, m.base(), nil, &all); notFound(err) {
		resp.State.RemoveResource(ctx)
		return
	} else if err != nil {
		resp.Diagnostics.AddError("reading the log drain", err.Error())
		return
	}
	for _, d := range all {
		if d.ID == m.ID.ValueString() {
			m.fill(&d)
			resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
			return
		}
	}
	resp.State.RemoveResource(ctx)
}

// Update changes what it's sent and its headers. A URL, a bucket or a search cluster that
// differs from the state's without a replace is stated for the first time (ModifyPlan): kept,
// not sent. Headers go whenever headers_wo_version changes, and replace every header the drain
// has: that's the first apply after an import too, when the file has any.
func (r *appLogDrainResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m, state, cfg appLogDrainModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	resp.Diagnostics.Append(req.Config.Get(ctx, &cfg)...)
	if resp.Diagnostics.HasError() {
		return
	}
	body := map[string]any{"previews": m.Previews.ValueBool()}
	for k, l := range map[string]types.List{"sources": m.Sources, "environments": m.Environments, "services": m.Services} {
		body[k] = list2strings(ctx, l, &resp.Diagnostics)
	}
	if !m.HeadersWOVersion.Equal(state.HeadersWOVersion) {
		body["headers"] = headers(cfg.HeadersWO)
	}
	if !m.Metrics.IsUnknown() && !m.Metrics.Equal(state.Metrics) {
		body["metrics"] = m.Metrics.ValueBool()
	}
	var d appLogDrain
	if err := r.c.call(ctx, http.MethodPatch, m.base()+"/"+url.PathEscape(m.ID.ValueString()), body, &d); err != nil {
		resp.Diagnostics.AddError("changing the log drain", err.Error())
		return
	}
	m.Secret, m.Stream = state.Secret, state.Stream
	m.fill(&d)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *appLogDrainResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m appLogDrainModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if err := r.c.call(ctx, http.MethodDelete, m.base()+"/"+url.PathEscape(m.ID.ValueString()), nil, nil); err != nil && !notFound(err) {
		resp.Diagnostics.AddError("removing the log drain", err.Error())
	}
}

// ImportState takes `prj_…/<id>`. Its target, its headers and its signing secret aren't read
// back: the first apply after it keeps the file's URL without sending it (roll changes none in
// place), and sends the file's headers, if it has any.
func (r *appLogDrainResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importParts(ctx, req, resp, "prj_…/<id>", "project", "id")
}

// The state at version 0.
type appLogDrainV0 struct {
	ID            types.String `tfsdk:"id"`
	Project       types.String `tfsdk:"project"`
	URL           types.String `tfsdk:"url"`
	Format        types.String `tfsdk:"format"`
	Headers       types.Map    `tfsdk:"headers"`
	Bucket        types.String `tfsdk:"bucket"`
	Prefix        types.String `tfsdk:"prefix"`
	Search        types.String `tfsdk:"search"`
	Namespace     types.String `tfsdk:"namespace"`
	RetentionDays types.Int64  `tfsdk:"retention_days"`
	Sources       types.List   `tfsdk:"sources"`
	Environments  types.List   `tfsdk:"environments"`
	Services      types.List   `tfsdk:"services"`
	Previews      types.Bool   `tfsdk:"previews"`
	Host          types.String `tfsdk:"host"`
	Stream        types.String `tfsdk:"stream"`
	Secret        types.String `tfsdk:"secret"`
}

// UpgradeState: version 0 kept `headers` in the state, and any URL. The headers leave it (they're
// headers_wo's now, sent again when the file gives them a version), and so does a URL with a
// login in it, which url refuses now.
func (r *appLogDrainResource) UpgradeState(context.Context) map[int64]resource.StateUpgrader {
	str, strs := schema.StringAttribute{Optional: true, Computed: true}, schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType}
	return map[int64]resource.StateUpgrader{0: {
		PriorSchema: &schema.Schema{Attributes: map[string]schema.Attribute{
			"id": str, "project": str, "url": schema.StringAttribute{Optional: true, Sensitive: true}, "format": str,
			"headers": schema.MapAttribute{Optional: true, Sensitive: true, ElementType: types.StringType},
			"bucket":  str, "prefix": str, "search": str, "namespace": str, "retention_days": schema.Int64Attribute{Optional: true},
			"sources": strs, "environments": strs, "services": strs, "previews": schema.BoolAttribute{Optional: true, Computed: true},
			"host": str, "stream": str, "secret": schema.StringAttribute{Computed: true, Sensitive: true},
		}},
		StateUpgrader: func(ctx context.Context, req resource.UpgradeStateRequest, resp *resource.UpgradeStateResponse) {
			var old appLogDrainV0
			resp.Diagnostics.Append(req.State.Get(ctx, &old)...)
			if resp.Diagnostics.HasError() {
				return
			}
			m := appLogDrainModel{ID: old.ID, Project: old.Project, URL: old.URL, Format: old.Format, HeadersWO: types.MapNull(types.StringType),
				Bucket: old.Bucket, Prefix: old.Prefix, Search: old.Search, Namespace: old.Namespace, RetentionDays: old.RetentionDays,
				Sources: old.Sources, Environments: old.Environments, Services: old.Services, Previews: old.Previews,
				Host: old.Host, Stream: old.Stream, Secret: old.Secret}
			if u, err := url.Parse(strings.TrimSpace(m.URL.ValueString())); err != nil || u.User != nil {
				m.URL = types.StringNull()
			}
			resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
		},
	}}
}
