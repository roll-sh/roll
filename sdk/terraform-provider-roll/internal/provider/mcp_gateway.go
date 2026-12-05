package provider

import (
	"context"
	"encoding/json"
	"net/http"
	"net/url"
	"os"
	"strings"

	"github.com/hashicorp/terraform-plugin-framework-validators/int64validator"
	"github.com/hashicorp/terraform-plugin-framework-validators/setvalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64default"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// The MCP gateway as code beyond registering an upstream (docs/mcp.md, "As code"): which of its
// tools, prompts and resources are pinned and by which hash, how a pinned one is offered (its
// curation and argument constraints), its hook and its recording. Each goes through the same
// route the dashboard and `roll mcp upstream` use, with the provider's token.
//
// A pin names the definition hash a person reviewed (`roll mcp upstream show` prints it): roll
// pins it only while the upstream still lists that definition, and a tool with findings only with
// the findings digest acknowledged. When the upstream changes a definition, roll holds the tool:
// the plan pins it again, and applying the old hash is refused until a person reads it again.

func upstreamPath(id string) string { return "/v1/mcp/upstreams/" + url.PathEscape(id) }

// upstreamView is GET /v1/mcp/upstreams/{id}: the upstream read again now, with its pins.
type upstreamView struct {
	Reachable bool           `json:"reachable"`
	Error     *string        `json:"error"`
	Tools     []pinnedView   `json:"tools"`
	Unpinned  []unpinnedView `json:"unpinned"`
	Prompts   []pinnedView   `json:"prompts"`
	Resources []pinnedView   `json:"resources"`
}

type pinnedView struct {
	Name           string          `json:"name"`
	Hash           string          `json:"hash"`
	State          string          `json:"state"`
	Held           string          `json:"held"`
	NowHash        string          `json:"now_hash"`
	Curation       json.RawMessage `json:"curation"`
	Findings       []any           `json:"findings"`
	FindingsDigest string          `json:"findings_digest"`
}

type unpinnedView struct {
	Name    string `json:"name"`
	Reason  string `json:"reason"`
	NowHash string `json:"now_hash"`
}

func (v *upstreamView) of(kind string) []pinnedView {
	switch kind {
	case "prompt":
		return v.Prompts
	case "resource":
		return v.Resources
	}
	return v.Tools
}

func readUpstream(ctx context.Context, c *client, id string) (*upstreamView, error) {
	var v upstreamView
	if err := c.call(ctx, http.MethodGet, upstreamPath(id), nil, &v); err != nil {
		return nil, err
	}
	return &v, nil
}

const gatewayOwner = "an upstream's pins, curation, hook, recording and mask are its managers': the operator's token, one with admin on mcp, or in a project one of its admins' (a hook, recording and mask only the operator's token, or a project admin signed in)"

// ── roll_mcp_upstream_pins ──

type mcpPinsResource struct{ c *client }

type mcpToolPin struct {
	Hash        types.String `tfsdk:"hash"`
	Acknowledge types.String `tfsdk:"acknowledge"`
}

type mcpItemPin struct {
	Hash types.String `tfsdk:"hash"`
}

type mcpPinsModel struct {
	ID        types.String          `tfsdk:"id"`
	Upstream  types.String          `tfsdk:"upstream"`
	Tools     map[string]mcpToolPin `tfsdk:"tools"`
	Prompts   map[string]mcpItemPin `tfsdk:"prompts"`
	Resources map[string]mcpItemPin `tfsdk:"resources"`
	Unpinned  types.Map             `tfsdk:"unpinned"`
}

func newMcpPinsResource() resource.Resource { return &mcpPinsResource{} }

func (r *mcpPinsResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_mcp_upstream_pins"
}

func (r *mcpPinsResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	hash := schema.StringAttribute{Required: true, Description: "The definition hash a person reviewed (`roll mcp upstream show` prints it): pinned only while the upstream still lists that definition."}
	items := func(what string) schema.MapNestedAttribute {
		return schema.MapNestedAttribute{Optional: true, Description: "Its pinned " + what + " by name, exactly these (left out: the " + what + " offered now stay as they are).",
			NestedObject: schema.NestedAttributeObject{Attributes: map[string]schema.Attribute{"hash": hash}}}
	}
	resp.Schema = schema.Schema{
		Description: "Which of an upstream's tools, prompts and resources roll offers, each pinned by the definition hash a person reviewed (docs/mcp.md, \"Pinned definitions\" and \"As code\"). Applying it is a review: roll pins exactly these, each only if the upstream still lists that definition, and a tool whose definition has findings only with its findings digest acknowledged. When the upstream changes a definition, roll holds the tool (offers it to nobody): the plan pins it again, applying the reviewed hash is refused, and unpinned shows the hash it lists now for a person to read and put in the configuration. Destroying it pins nothing: none of the upstream's tools is offered.",
		Attributes: map[string]schema.Attribute{
			"id":       schema.StringAttribute{Computed: true, Description: "The upstream's id.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"upstream": schema.StringAttribute{Required: true, PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()}, Description: "The upstream (mcpu_…)."},
			"tools": schema.MapNestedAttribute{Optional: true, Description: "Its pinned tools by the upstream's own name, exactly these (left out: the tools offered now stay as they are).",
				NestedObject: schema.NestedAttributeObject{Attributes: map[string]schema.Attribute{
					"hash":        hash,
					"acknowledge": schema.StringAttribute{Optional: true, Description: "The findings_digest a person read, for a tool whose definition has findings (docs/mcp.md, \"Scanned before pinning\"). A finding of hidden characters can't be acknowledged."},
				}}},
			"prompts":   items("prompts"),
			"resources": items("resources"),
			"unpinned": schema.MapAttribute{Computed: true, ElementType: types.StringType,
				Description: "What the upstream lists that isn't offered, by name: its hash now. A new tool, prompt or resource, or one that changed since its pin was reviewed (held: it's out of tools, prompts or resources until it's pinned again)."},
		},
	}
}

func (r *mcpPinsResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	if c, ok := req.ProviderData.(*client); ok {
		r.c = c
	}
}

func (r *mcpPinsResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), req.ID)...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("upstream"), req.ID)...)
}

// refusedPin says why roll didn't pin what the configuration names.
func refusedPin(d *diag.Diagnostics, err error) {
	if e, ok := err.(*apiError); ok {
		switch e.code {
		case "moved":
			d.AddError("the upstream changed since it was reviewed", e.message+": it lists another definition than the hash in the configuration. Nothing was pinned: a person reads it (`roll mcp upstream show`) and puts the hash they reviewed in the configuration.")
			return
		case "unacknowledged", "hidden_characters":
			d.AddError("a tool's definition has findings", e.message+": nothing was pinned. Read them (`roll mcp upstream show`) and set acknowledge to the findings_digest you read; hidden characters can't be acknowledged.")
			return
		}
	}
	accessDenied(d, "pinning the upstream's tools", gatewayOwner, err)
}

// pin reviews the upstream so exactly what the model names is pinned (a kind it leaves out keeps
// what's offered now).
func (r *mcpPinsResource) pin(ctx context.Context, m *mcpPinsModel, d *diag.Diagnostics) {
	id := m.Upstream.ValueString()
	v, err := readUpstream(ctx, r.c, id)
	if err != nil {
		accessDenied(d, "reading the upstream", gatewayOwner, err)
		return
	}
	offered := func(kind string) map[string]string {
		out := map[string]string{}
		for _, p := range v.of(kind) {
			if p.State == "offered" {
				out[p.Name] = p.Hash
			}
		}
		return out
	}
	body := map[string]any{}
	ack := map[string]string{}
	if m.Tools == nil {
		body["tools"] = offered("tool")
	} else {
		pinned := offered("tool")
		tools := map[string]string{}
		for n, t := range m.Tools {
			tools[n] = t.Hash.ValueString()
			// An acknowledgement goes with a pin that changes: one pinned unchanged keeps its own.
			if !t.Acknowledge.IsNull() && pinned[n] != t.Hash.ValueString() {
				ack[n] = t.Acknowledge.ValueString()
			}
		}
		body["tools"] = tools
	}
	for kind, items := range map[string]map[string]mcpItemPin{"prompt": m.Prompts, "resource": m.Resources} {
		if items == nil {
			body[kind+"s"] = offered(kind)
			continue
		}
		named := map[string]string{}
		for n, i := range items {
			named[n] = i.Hash.ValueString()
		}
		body[kind+"s"] = named
	}
	if len(ack) > 0 {
		body["acknowledge"] = ack
	}
	if err := r.c.call(ctx, http.MethodPost, upstreamPath(id)+"/review", body, nil); err != nil {
		refusedPin(d, err)
		return
	}
	m.ID = m.Upstream
	r.fill(ctx, m, d)
}

// fill reads the pins back: what's offered, by the hash it was pinned with. One that changed at
// the upstream or is gone is held, offered to nobody, so it's left out (the plan pins it again,
// and roll refuses the old hash); `unpinned` has the hash it lists now. An upstream that can't be
// read leaves what was pinned.
func (r *mcpPinsResource) fill(ctx context.Context, m *mcpPinsModel, d *diag.Diagnostics) bool {
	v, err := readUpstream(ctx, r.c, m.Upstream.ValueString())
	if notFound(err) {
		return false
	}
	if err != nil {
		accessDenied(d, "reading the upstream", gatewayOwner, err)
		return true
	}
	// Offered (or roll couldn't read the upstream to tell): its pin. Held because it changed or
	// is gone: it's offered to nobody, so it isn't in the state, and the plan pins it again.
	now := func(p pinnedView) (string, bool) {
		return p.Hash, p.State == "offered" || p.Held == "unreachable"
	}
	imported := m.Tools == nil && m.Prompts == nil && m.Resources == nil && m.Unpinned.IsNull()
	if m.Tools != nil || (imported && len(v.Tools) > 0) {
		tools := map[string]mcpToolPin{}
		for _, p := range v.Tools {
			if h, ok := now(p); ok {
				// What was acknowledged is the configuration's: roll answers the digest of what
				// pinning it now would pin, not what a person read.
				ack := types.StringNull()
				if had, ok := m.Tools[p.Name]; ok {
					ack = had.Acknowledge
				}
				tools[p.Name] = mcpToolPin{Hash: types.StringValue(h), Acknowledge: ack}
			}
		}
		m.Tools = tools
	}
	for _, k := range []struct {
		kind  string
		items *map[string]mcpItemPin
	}{{"prompt", &m.Prompts}, {"resource", &m.Resources}} {
		if *k.items == nil && !(imported && len(v.of(k.kind)) > 0) {
			continue
		}
		out := map[string]mcpItemPin{}
		for _, p := range v.of(k.kind) {
			if h, ok := now(p); ok {
				out[p.Name] = mcpItemPin{Hash: types.StringValue(h)}
			}
		}
		*k.items = out
	}
	unpinned := map[string]string{}
	for _, u := range v.Unpinned {
		if u.Reason == "new" {
			unpinned[u.Name] = u.NowHash
		}
	}
	for _, kind := range []string{"tool", "prompt", "resource"} {
		for _, p := range v.of(kind) {
			if p.Held == "changed" {
				unpinned[p.Name] = p.NowHash
			}
		}
	}
	mv, diags := types.MapValueFrom(ctx, types.StringType, unpinned)
	d.Append(diags...)
	m.Unpinned = mv
	m.ID = m.Upstream
	return true
}

func (r *mcpPinsResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m mcpPinsModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	r.pin(ctx, &m, &resp.Diagnostics)
	if !resp.Diagnostics.HasError() {
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

func (r *mcpPinsResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m mcpPinsModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if !r.fill(ctx, &m, &resp.Diagnostics) {
		resp.State.RemoveResource(ctx)
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *mcpPinsResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m mcpPinsModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	r.pin(ctx, &m, &resp.Diagnostics)
	if !resp.Diagnostics.HasError() {
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

// Delete pins nothing: none of the upstream's tools, prompts or resources is offered.
func (r *mcpPinsResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m mcpPinsModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	none := map[string]any{"tools": map[string]string{}, "prompts": map[string]string{}, "resources": map[string]string{}}
	err := r.c.call(ctx, http.MethodPost, upstreamPath(m.Upstream.ValueString())+"/review", none, nil)
	if err != nil && !notFound(err) {
		accessDenied(&resp.Diagnostics, "unpinning the upstream's tools", gatewayOwner, err)
	}
}

// ── roll_mcp_tool_curation ──

type mcpCurationResource struct{ c *client }

type mcpCurationModel struct {
	ID          types.String `tfsdk:"id"`
	Upstream    types.String `tfsdk:"upstream"`
	Kind        types.String `tfsdk:"kind"`
	Name        types.String `tfsdk:"name"`
	Alias       types.String `tfsdk:"alias"`
	Description types.String `tfsdk:"description"`
	Hidden      types.Bool   `tfsdk:"hidden"`
	Action      types.String `tfsdk:"action"`
	ResourceArg types.String `tfsdk:"resource_arg"`
	Constraints types.String `tfsdk:"constraints"`
}

func newMcpCurationResource() resource.Resource { return &mcpCurationResource{} }

func (r *mcpCurationResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_mcp_tool_curation"
}

func (r *mcpCurationResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	replace := []planmodifier.String{stringplanmodifier.RequiresReplace()}
	resp.Schema = schema.Schema{
		Description: "How one pinned tool (or prompt, or resource) of an upstream is offered, without unpinning it (docs/mcp.md, \"Curating\" and \"Argument constraints\"): listed under another name, described in your words, hidden, decided as a stricter action, one argument marked as what a call is about, and named argument constraint sets that a rule `within` one reaches. Rules always name the upstream's own tool name. It's kept beside the pin, so reviewing the tool again keeps it; it needs the tool pinned (depend on its roll_mcp_upstream_pins). Destroying it clears every field.",
		Attributes: map[string]schema.Attribute{
			"id":           schema.StringAttribute{Computed: true, Description: "<upstream>/<name>, or <upstream>/<kind>/<name> for a prompt or a resource.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"upstream":     schema.StringAttribute{Required: true, PlanModifiers: replace, Description: "The upstream (mcpu_…)."},
			"kind":         schema.StringAttribute{Optional: true, Computed: true, Default: stringdefault.StaticString("tool"), PlanModifiers: replace, Validators: []validator.String{stringvalidator.OneOf("tool", "prompt", "resource")}, Description: "tool (the default), prompt or resource: a prompt's or a resource's curation is its alias and hidden alone."},
			"name":         schema.StringAttribute{Required: true, PlanModifiers: replace, Description: "Its own name at the upstream, never an alias."},
			"alias":        schema.StringAttribute{Optional: true, Description: "Listed as <upstream>__<alias> instead of its own name."},
			"description":  schema.StringAttribute{Optional: true, Description: "Your description (at most 2 KiB), shown to models instead of the upstream's."},
			"hidden":       schema.BoolAttribute{Optional: true, Computed: true, Default: booldefault.StaticBool(false), Description: "Pinned, and offered to nobody."},
			"action":       schema.StringAttribute{Optional: true, Validators: []validator.String{stringvalidator.OneOf("write", "delete")}, Description: "Decide its calls as this action when it's stricter than its annotations gave it (never a looser one: roll refuses that)."},
			"resource_arg": schema.StringAttribute{Optional: true, Description: "The one string argument a call is about (`repo`), so a rule can name the values a token may call it for."},
			"constraints":  schema.StringAttribute{Optional: true, Description: "Its argument constraint sets as JSON (jsonencode), `{\"<set>\": {\"<argument>\": {one_of?, min?, max?, glob?, absent?}}}`: a rule `within` a set reaches only calls that meet it, and a guardrail `outside` one refuses the ones that don't."},
		},
	}
}

func (r *mcpCurationResource) ValidateConfig(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	var m mcpCurationModel
	if req.Config.Get(ctx, &m).HasError() {
		return
	}
	if k := m.Kind.ValueString(); k == "prompt" || k == "resource" {
		for name, v := range map[string]types.String{"description": m.Description, "action": m.Action, "resource_arg": m.ResourceArg, "constraints": m.Constraints} {
			if !v.IsNull() {
				resp.Diagnostics.AddAttributeError(path.Root(name), "a "+k+"'s curation is its alias and hidden", "drop "+name+": only a tool takes it.")
			}
		}
	}
	if !m.Constraints.IsNull() && !m.Constraints.IsUnknown() {
		var sets map[string]any
		if json.Unmarshal([]byte(m.Constraints.ValueString()), &sets) != nil {
			resp.Diagnostics.AddAttributeError(path.Root("constraints"), "constraints is a JSON object of sets", `jsonencode({ small = { amount = { max = 500 } } })`)
		}
	}
}

func (r *mcpCurationResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	if c, ok := req.ProviderData.(*client); ok {
		r.c = c
	}
}

func (r *mcpCurationResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	parts := strings.Split(req.ID, "/")
	kind, name := "tool", ""
	switch len(parts) {
	case 2:
		name = parts[1]
	case 3:
		kind, name = parts[1], parts[2]
	default:
		resp.Diagnostics.AddError("import id", "<upstream>/<tool>, or <upstream>/prompt/<name> or <upstream>/resource/<name>")
		return
	}
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), req.ID)...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("upstream"), parts[0])...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("kind"), kind)...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("name"), name)...)
}

func (m *mcpCurationModel) path() string {
	return upstreamPath(m.Upstream.ValueString()) + "/" + m.Kind.ValueString() + "s/" + url.PathEscape(m.Name.ValueString()) + "/curation"
}

func (m *mcpCurationModel) id() types.String {
	if m.Kind.ValueString() == "tool" {
		return types.StringValue(m.Upstream.ValueString() + "/" + m.Name.ValueString())
	}
	return types.StringValue(m.Upstream.ValueString() + "/" + m.Kind.ValueString() + "/" + m.Name.ValueString())
}

func stringOrNil(v types.String) any {
	if v.IsNull() || v.IsUnknown() {
		return nil
	}
	return v.ValueString()
}

// put sends every field: one the configuration leaves out is cleared.
func (r *mcpCurationResource) put(ctx context.Context, m *mcpCurationModel) error {
	body := map[string]any{"alias": stringOrNil(m.Alias), "hidden": m.Hidden.ValueBool()}
	if m.Kind.ValueString() == "tool" {
		body["description"], body["action"], body["resource_arg"], body["constraints"] = stringOrNil(m.Description), stringOrNil(m.Action), stringOrNil(m.ResourceArg), nil
		if !m.Constraints.IsNull() {
			var sets any
			_ = json.Unmarshal([]byte(m.Constraints.ValueString()), &sets)
			body["constraints"] = sets
		}
	}
	if err := r.c.call(ctx, http.MethodPut, m.path(), body, nil); err != nil {
		return err
	}
	m.ID = m.id()
	return nil
}

func (r *mcpCurationResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m mcpCurationModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if err := r.put(ctx, &m); err != nil {
		accessDenied(&resp.Diagnostics, "curating the "+m.Kind.ValueString(), gatewayOwner, err)
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *mcpCurationResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m mcpCurationModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	v, err := readUpstream(ctx, r.c, m.Upstream.ValueString())
	if notFound(err) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		accessDenied(&resp.Diagnostics, "reading the upstream", gatewayOwner, err)
		return
	}
	var found *pinnedView
	for i, p := range v.of(m.Kind.ValueString()) {
		if p.Name == m.Name.ValueString() {
			found = &v.of(m.Kind.ValueString())[i]
		}
	}
	// No longer pinned: its curation went with the pin.
	if found == nil {
		resp.State.RemoveResource(ctx)
		return
	}
	var c struct {
		Alias       *string        `json:"alias"`
		Description *string        `json:"description"`
		Hidden      bool           `json:"hidden"`
		Action      *string        `json:"action"`
		ResourceArg *string        `json:"resource_arg"`
		Constraints map[string]any `json:"constraints"`
	}
	_ = json.Unmarshal(found.Curation, &c)
	m.Alias, m.Hidden = types.StringPointerValue(c.Alias), types.BoolValue(c.Hidden)
	if m.Kind.ValueString() == "tool" {
		m.Description, m.Action, m.ResourceArg = types.StringPointerValue(c.Description), types.StringPointerValue(c.Action), types.StringPointerValue(c.ResourceArg)
		var had any
		if !m.Constraints.IsNull() {
			_ = json.Unmarshal([]byte(m.Constraints.ValueString()), &had)
		}
		switch {
		case len(c.Constraints) == 0:
			m.Constraints = types.StringNull()
		case !sameJSON(had, any(c.Constraints)):
			text, _ := json.Marshal(c.Constraints)
			m.Constraints = types.StringValue(string(text))
		}
	}
	m.ID = m.id()
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *mcpCurationResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m mcpCurationModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if err := r.put(ctx, &m); err != nil {
		accessDenied(&resp.Diagnostics, "curating the "+m.Kind.ValueString(), gatewayOwner, err)
		return
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *mcpCurationResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m mcpCurationModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	cleared := mcpCurationModel{Upstream: m.Upstream, Kind: m.Kind, Name: m.Name, Hidden: types.BoolValue(false), Constraints: types.StringNull()}
	// Unpinned already (its pins went first): its curation went with it.
	if err := r.put(ctx, &cleared); err != nil && !notFound(err) {
		accessDenied(&resp.Diagnostics, "clearing the "+m.Kind.ValueString()+"'s curation", gatewayOwner, err)
	}
}

// ── roll_mcp_upstream_hook ──

type mcpHookResource struct{ c *client }

type mcpHookModel struct {
	ID         types.String `tfsdk:"id"`
	Upstream   types.String `tfsdk:"upstream"`
	URL        types.String `tfsdk:"url"`
	Origin     types.String `tfsdk:"origin"`
	SecretFile types.String `tfsdk:"secret_file"`
}

func newMcpHookResource() resource.Resource { return &mcpHookResource{} }

func (r *mcpHookResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_mcp_upstream_hook"
}

func (r *mcpHookResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "An upstream's hook (docs/mcp.md, \"Hooks\"): an https endpoint roll asks about every call of the upstream's tools, prompts and resources, before it's sent and after it's answered, which allows, refuses or redacts it. The operator's token alone (or a project admin signed in) sets one. roll makes its signing secret and answers it once: it's never in the plan or the state. Set secret_file to have it written there (0600); without one, it's dropped and a warning says so.",
		Attributes: map[string]schema.Attribute{
			"id":       schema.StringAttribute{Computed: true, Description: "The upstream's id.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"upstream": schema.StringAttribute{Required: true, PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()}, Description: "The upstream (mcpu_…)."},
			"url": schema.StringAttribute{Required: true, Sensitive: true, PlanModifiers: []planmodifier.String{replaceUnlessAtOrigin("A new URL sets the hook again, with a new secret.")},
				Description: "Where roll POSTs each call (https on a public address). Sensitive (a URL can carry a token), and in the state as written. roll answers only its origin, so a new path at the same origin is taken as the same hook; another origin sets it again, with a new secret."},
			"origin":      schema.StringAttribute{Computed: true, Description: "The URL's origin, as roll answers it.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"secret_file": schema.StringAttribute{Optional: true, Description: "A file the signing secret is written to (0600) when roll makes one. The secret is never in the state."},
		},
	}
}

func (r *mcpHookResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	if c, ok := req.ProviderData.(*client); ok {
		r.c = c
	}
}

func (r *mcpHookResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), req.ID)...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("upstream"), req.ID)...)
}

func (r *mcpHookResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m mcpHookModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	var set struct {
		Hook   struct{ Origin string } `json:"hook"`
		Secret string                  `json:"secret"`
	}
	if err := r.c.call(ctx, http.MethodPut, upstreamPath(m.Upstream.ValueString())+"/hook", map[string]any{"url": m.URL.ValueString()}, &set); err != nil {
		accessDenied(&resp.Diagnostics, "setting the upstream's hook", gatewayOwner, err)
		return
	}
	switch {
	case !m.SecretFile.IsNull():
		err := os.WriteFile(m.SecretFile.ValueString(), []byte(set.Secret+"\n"), 0o600)
		if err == nil {
			err = os.Chmod(m.SecretFile.ValueString(), 0o600)
		}
		if err != nil {
			resp.Diagnostics.AddWarning("the hook's signing secret wasn't written", "the hook is set, and "+m.SecretFile.ValueString()+": "+err.Error()+". Set it again to make a new secret (taint this resource, or `roll mcp upstream hook --url`).")
		}
	default:
		resp.Diagnostics.AddWarning("the hook's signing secret was dropped", "roll made it and answers it once; Terraform keeps none of it. Set secret_file to have it written to a file, then replace this resource for a new one.")
	}
	m.ID, m.Origin = m.Upstream, types.StringValue(set.Hook.Origin)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *mcpHookResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m mcpHookModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	u, err := (&mcpUpstreamResource{c: r.c}).find(ctx, m.Upstream.ValueString())
	if err != nil {
		accessDenied(&resp.Diagnostics, "reading the upstream", gatewayOwner, err)
		return
	}
	if u == nil || u.Hook == nil {
		resp.State.RemoveResource(ctx)
		return
	}
	m.ID, m.Origin = m.Upstream, types.StringValue(u.Hook.Origin)
	if !m.URL.IsNull() && !sameOrigin(m.URL.ValueString(), u.Hook.Origin) {
		m.URL = types.StringNull()
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

// Update takes an imported hook's URL (at its origin) and a new secret_file: nothing for roll.
func (r *mcpHookResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state mcpHookModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	plan.ID, plan.Origin = state.ID, state.Origin
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *mcpHookResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m mcpHookModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if err := r.c.call(ctx, http.MethodDelete, upstreamPath(m.Upstream.ValueString())+"/hook", nil, nil); err != nil && !notFound(err) {
		accessDenied(&resp.Diagnostics, "taking the upstream's hook off", gatewayOwner, err)
	}
}

// ── roll_mcp_upstream_recording ──

type mcpRecordingResource struct{ c *client }

type mcpRecordingModel struct {
	ID            types.String `tfsdk:"id"`
	Upstream      types.String `tfsdk:"upstream"`
	RetentionDays types.Int64  `tfsdk:"retention_days"`
}

func newMcpRecordingResource() resource.Resource { return &mcpRecordingResource{} }

func (r *mcpRecordingResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_mcp_upstream_recording"
}

func (r *mcpRecordingResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "An upstream's calls recorded (docs/mcp.md, \"Recording an upstream's calls\"): sealed, credentials redacted, read as reveal and audited. The operator's token alone (or a project admin signed in) turns it on. Destroying it records nothing more; what was kept stays until it expires.",
		Attributes: map[string]schema.Attribute{
			"id":             schema.StringAttribute{Computed: true, Description: "The upstream's id.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"upstream":       schema.StringAttribute{Required: true, PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()}, Description: "The upstream (mcpu_…)."},
			"retention_days": schema.Int64Attribute{Optional: true, Computed: true, Default: int64default.StaticInt64(30), Validators: []validator.Int64{int64validator.Between(1, 365)}, Description: "How long a record is kept: 1 to 365 days (30)."},
		},
	}
}

func (r *mcpRecordingResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	if c, ok := req.ProviderData.(*client); ok {
		r.c = c
	}
}

func (r *mcpRecordingResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), req.ID)...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("upstream"), req.ID)...)
}

func (r *mcpRecordingResource) set(ctx context.Context, m *mcpRecordingModel, d *diag.Diagnostics) {
	if err := r.c.call(ctx, http.MethodPut, upstreamPath(m.Upstream.ValueString())+"/recording", map[string]any{"retention_days": m.RetentionDays.ValueInt64()}, nil); err != nil {
		accessDenied(d, "recording the upstream's calls", gatewayOwner, err)
	}
	m.ID = m.Upstream
}

func (r *mcpRecordingResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m mcpRecordingModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	r.set(ctx, &m, &resp.Diagnostics)
	if !resp.Diagnostics.HasError() {
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

func (r *mcpRecordingResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m mcpRecordingModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	u, err := (&mcpUpstreamResource{c: r.c}).find(ctx, m.Upstream.ValueString())
	if err != nil {
		accessDenied(&resp.Diagnostics, "reading the upstream", gatewayOwner, err)
		return
	}
	if u == nil || u.Recording == nil {
		resp.State.RemoveResource(ctx)
		return
	}
	m.ID, m.RetentionDays = m.Upstream, types.Int64Value(u.Recording.RetentionDays)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *mcpRecordingResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m mcpRecordingModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	r.set(ctx, &m, &resp.Diagnostics)
	if !resp.Diagnostics.HasError() {
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

func (r *mcpRecordingResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m mcpRecordingModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if err := r.c.call(ctx, http.MethodDelete, upstreamPath(m.Upstream.ValueString())+"/recording", nil, nil); err != nil && !notFound(err) {
		accessDenied(&resp.Diagnostics, "stopping the upstream's recording", gatewayOwner, err)
	}
}

// ── roll_mcp_upstream_mask ──

// The kinds of sensitive data roll finds (docs/mcp.md, "Sensitive data in the gateway").
var sensitiveKinds = []string{"card", "iban", "email", "ssn", "national_id"}

type mcpMaskResource struct{ c *client }

type mcpMaskModel struct {
	ID       types.String `tfsdk:"id"`
	Upstream types.String `tfsdk:"upstream"`
	Kinds    types.Set    `tfsdk:"kinds"`
}

func newMcpMaskResource() resource.Resource { return &mcpMaskResource{} }

func (r *mcpMaskResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_mcp_upstream_mask"
}

func (r *mcpMaskResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "The kinds of sensitive data roll masks in an upstream's answers before its hook, its recording or a model reads them (docs/mcp.md, \"Sensitive data in the gateway\"). Every kind is found and marks the token private for the flow guard, masked or not. The operator's token alone (or a project admin signed in) sets it. Destroying it masks nothing.",
		Attributes: map[string]schema.Attribute{
			"id":       schema.StringAttribute{Computed: true, Description: "The upstream's id.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"upstream": schema.StringAttribute{Required: true, PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace()}, Description: "The upstream (mcpu_…)."},
			"kinds": schema.SetAttribute{
				Required:    true,
				ElementType: types.StringType,
				Validators:  []validator.Set{setvalidator.SizeAtLeast(1), setvalidator.ValueStringsAre(stringvalidator.OneOf(sensitiveKinds...))},
				Description: "What's masked: card ([card ••••1234]), iban, email (in bulk), ssn, national_id.",
			},
		},
	}
}

func (r *mcpMaskResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	if c, ok := req.ProviderData.(*client); ok {
		r.c = c
	}
}

func (r *mcpMaskResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), req.ID)...)
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("upstream"), req.ID)...)
}

func (r *mcpMaskResource) set(ctx context.Context, m *mcpMaskModel, d *diag.Diagnostics) {
	var kinds []string
	d.Append(m.Kinds.ElementsAs(ctx, &kinds, false)...)
	if d.HasError() {
		return
	}
	if err := r.c.call(ctx, http.MethodPatch, upstreamPath(m.Upstream.ValueString()), map[string]any{"mask": kinds}, nil); err != nil {
		accessDenied(d, "masking sensitive data in the upstream's answers", gatewayOwner, err)
	}
	m.ID = m.Upstream
}

func (r *mcpMaskResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m mcpMaskModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	r.set(ctx, &m, &resp.Diagnostics)
	if !resp.Diagnostics.HasError() {
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

func (r *mcpMaskResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m mcpMaskModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	u, err := (&mcpUpstreamResource{c: r.c}).find(ctx, m.Upstream.ValueString())
	if err != nil {
		accessDenied(&resp.Diagnostics, "reading the upstream", gatewayOwner, err)
		return
	}
	if u == nil || len(u.Mask) == 0 {
		resp.State.RemoveResource(ctx)
		return
	}
	kinds, diags := types.SetValueFrom(ctx, types.StringType, u.Mask)
	resp.Diagnostics.Append(diags...)
	m.ID, m.Kinds = m.Upstream, kinds
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *mcpMaskResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m mcpMaskModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	r.set(ctx, &m, &resp.Diagnostics)
	if !resp.Diagnostics.HasError() {
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
	}
}

func (r *mcpMaskResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m mcpMaskModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if err := r.c.call(ctx, http.MethodPatch, upstreamPath(m.Upstream.ValueString()), map[string]any{"mask": nil}, nil); err != nil && !notFound(err) {
		accessDenied(&resp.Diagnostics, "unmasking the upstream's answers", gatewayOwner, err)
	}
}
