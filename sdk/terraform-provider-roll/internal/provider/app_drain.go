package provider

import (
	"context"
	"net/http"
	"net/url"

	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/listdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/tfsdk"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// roll apps' log drains as code (docs/apps/http-api.md, `…/projects/{project}/drains`): where a
// project's logs go.

// ── roll_app_log_drain ──

type appLogDrainResource struct{ c *client }

type appLogDrainModel struct {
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
	Stream       string   `json:"stream"`
	Secret       string   `json:"secret"`
}

// A drain's target is never answered, so an imported drain's state has none of it. `madeHere`
// tells the two apart: a drain this provider made has one of url, bucket and search.
func madeHere(ctx context.Context, state tfsdk.State) bool {
	if state.Raw.IsNull() {
		return false
	}
	for _, k := range []string{"url", "bucket", "search"} {
		var v types.String
		if d := state.GetAttribute(ctx, path.Root(k), &v); !d.HasError() && !v.IsNull() {
			return true
		}
	}
	return false
}

// newTarget: a new value is a new drain (the API changes no target in place), except on an
// imported one, whose target the configuration states for the first time.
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

func newAppLogDrainResource() resource.Resource { return &appLogDrainResource{} }

func (r *appLogDrainResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_app_log_drain"
}

func (r *appLogDrainResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	keep := []planmodifier.String{stringplanmodifier.UseStateForUnknown()}
	target := []planmodifier.String{newTarget{}}
	list := func(of ...string) types.List { return strings2list(of) }
	resp.Schema = schema.Schema{
		Description: "A project's log drain: where its services' logs go (an HTTPS endpoint, an OTLP collector, syslog over TLS, an S3 bucket, a roll storage bucket or a roll search cluster). At most five a project. " +
			"Its target is write-only: roll seals `url` and `headers` and never answers them, so they're kept from the configuration and a change made to them elsewhere isn't seen.",
		Attributes: map[string]schema.Attribute{
			"id":             schema.StringAttribute{Computed: true, PlanModifiers: keep},
			"project":        schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: append([]planmodifier.String{stringplanmodifier.RequiresReplace()}, keep...), Description: "prj_…; the provider's project when left out."},
			"url":            schema.StringAttribute{Optional: true, Sensitive: true, PlanModifiers: target, Description: "Where it sends: `https://…` (a public host), `syslog+tls://host:port` for syslog, `https://<endpoint>/<bucket>[/<prefix>]` for s3. Write-only: never read back, and a new one is a new drain. One of url, bucket and search."},
			"format":         schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: append([]planmodifier.String{stringplanmodifier.RequiresReplace()}, keep...), Description: "With url: ndjson (signed batches of lines, the default), otlp, syslog or s3. A new one is a new drain."},
			"headers":        schema.MapAttribute{Optional: true, Sensitive: true, ElementType: types.StringType, Description: "Headers it's sent with (a vendor's API key; an s3 drain's `aws-access-key-id`, `aws-secret-access-key` and `aws-region`): at most 10. Write-only: sealed by roll and never read back; a change here replaces them all, one made elsewhere isn't seen."},
			"bucket":         schema.StringAttribute{Optional: true, PlanModifiers: target, Description: "Instead of url: a roll storage bucket on the project's canvas, written with a key roll makes for the drain. Not read back."},
			"prefix":         schema.StringAttribute{Optional: true, PlanModifiers: target, Description: "With bucket: the folder its objects go under. Not read back."},
			"search":         schema.StringAttribute{Optional: true, PlanModifiers: target, Description: "Instead of url: a roll search cluster on the project's canvas, appended to with a key roll makes for the drain. Not read back."},
			"namespace":      schema.StringAttribute{Optional: true, PlanModifiers: target, Description: "With search: the data stream is `logs-roll.apps-<namespace>` (random when left out; `stream` says). Not read back."},
			"retention_days": schema.Int64Attribute{Optional: true, PlanModifiers: []planmodifier.Int64{newTarget{}}, Description: "With search: how long the stream keeps its lines, 1–3650 (30 when left out). Not read back."},
			"sources":        schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType, Default: listdefault.StaticValue(list("runtime")), Description: "What it's sent: some of runtime (the default), http, build, audit, traces and metrics."},
			"environments":   schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType, Default: listdefault.StaticValue(list()), Description: "Only these environments' (every one's when left out)."},
			"services":       schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType, Default: listdefault.StaticValue(list()), Description: "Only these services', by id (`roll_app_service.web.id`: a name is answered as its id); every one's when left out."},
			"previews":       schema.BoolAttribute{Optional: true, Computed: true, Default: booldefault.StaticBool(false), Description: "Preview environments' too."},
			"host":           schema.StringAttribute{Computed: true, PlanModifiers: keep, Description: "Where it sends, by host."},
			"stream":         schema.StringAttribute{Computed: true, PlanModifiers: keep, Description: "A search drain's data stream (given when it's made)."},
			"secret":         schema.StringAttribute{Computed: true, Sensitive: true, PlanModifiers: keep, Description: "What its batches are signed with (given once, when it's made)."},
		},
	}
}

func (r *appLogDrainResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	r.c = configure(req)
}

// ValidateConfig: one target.
func (r *appLogDrainResource) ValidateConfig(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	var m appLogDrainModel
	resp.Diagnostics.Append(req.Config.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	n := 0
	for _, v := range []types.String{m.URL, m.Bucket, m.Search} {
		if !v.IsNull() {
			n++
		}
	}
	if n != 1 {
		resp.Diagnostics.AddError("where does it send?", "set one of url, bucket and search")
	}
}

func (m *appLogDrainModel) base() string {
	return "/v1/apps/projects/" + url.PathEscape(m.Project.ValueString()) + "/drains"
}

// fill sets what the API answers; the target stays the configuration's.
func (m *appLogDrainModel) fill(d *appLogDrain) {
	m.ID, m.Project, m.Host, m.Format, m.Previews = types.StringValue(d.ID), types.StringValue(d.Project), types.StringValue(d.Host), types.StringValue(d.Format), types.BoolValue(d.Previews)
	m.Sources, m.Environments, m.Services = strings2list(d.Sources), strings2list(d.Environments), strings2list(d.Services)
	for v, got := range map[*types.String]string{&m.Secret: d.Secret, &m.Stream: d.Stream} {
		if got != "" {
			*v = types.StringValue(got)
		} else if v.IsUnknown() || v.IsNull() {
			*v = types.StringValue("")
		}
	}
}

// headers is the body's headers: none as an empty object, which removes them.
func (m *appLogDrainModel) headers() map[string]string {
	out := map[string]string{}
	for k, v := range m.Headers.Elements() {
		if s, ok := v.(types.String); ok {
			out[k] = s.ValueString()
		}
	}
	return out
}

func (r *appLogDrainResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m appLogDrainModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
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
	for k, v := range map[string]types.String{"url": m.URL, "format": m.Format, "bucket": m.Bucket, "prefix": m.Prefix, "search": m.Search, "namespace": m.Namespace} {
		if given(v) {
			body[k] = v.ValueString()
		}
	}
	if givenInt(m.RetentionDays) {
		body["retention_days"] = m.RetentionDays.ValueInt64()
	}
	if h := m.headers(); len(h) > 0 {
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

// Update changes what it's sent and its headers. A target that differs from the state's without
// a replace is an imported drain's, stated for the first time: kept, not sent.
func (r *appLogDrainResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m, state appLogDrainModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	body := map[string]any{"previews": m.Previews.ValueBool()}
	for k, l := range map[string]types.List{"sources": m.Sources, "environments": m.Environments, "services": m.Services} {
		body[k] = list2strings(ctx, l, &resp.Diagnostics)
	}
	// Only when they changed: they replace every header, and a bucket drain's key is roll's.
	if !m.Headers.Equal(state.Headers) {
		body["headers"] = m.headers()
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
// back: the first apply after it keeps the configuration's without sending them.
func (r *appLogDrainResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importParts(ctx, req, resp, "prj_…/<id>", "project", "id")
}

