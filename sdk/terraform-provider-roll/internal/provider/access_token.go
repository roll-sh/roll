package provider

import (
	"context"
	"encoding/json"
	"net/http"
	"net/url"
	"time"

	"github.com/hashicorp/terraform-plugin-framework-validators/int64validator"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// roll_token: a scoped token with any rules (docs/permissions.md, "The grant"), made through
// POST /v1/access/tokens. Its name, rules, expiry and limits change in place on the grant
// (PATCH /v1/access/tokens/{id}), so the secret stays; destroying it revokes it.
type accessTokenResource struct{ c *client }

type accessTokenModel struct {
	ID            types.String `tfsdk:"id"`
	Name          types.String `tfsdk:"name"`
	Rules         types.String `tfsdk:"rules"`
	ExpiresAt     types.String `tfsdk:"expires_at"`
	IPAllow       types.List   `tfsdk:"ip_allow"`
	RatePerMinute types.Int64  `tfsdk:"rate_per_minute"`
	AskOtherwise  types.Bool   `tfsdk:"ask_otherwise"`
	Token         types.String `tfsdk:"token"`
}

func newAccessTokenResource() resource.Resource { return &accessTokenResource{} }

func (r *accessTokenResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_token"
}

func (r *accessTokenResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	resp.Schema = schema.Schema{
		Description: "A roll token with rules of any product (docs/permissions.md). Made with the operator's token, or a token with admin on access (which makes only rules it covers). Its name, rules, expiry and limits change in place: the secret stays. The secret is in the state (sensitive), set once when it's made and never read back: keep the state as private as the token, or use roll_machine_client, which has none. Destroying it revokes it at once.",
		Attributes: map[string]schema.Attribute{
			"id":   schema.StringAttribute{Computed: true, Description: "The token's id (tok_…).", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"name": schema.StringAttribute{Required: true, Description: "A name it's recognised by."},
			"rules": schema.StringAttribute{Required: true,
				Description: `Its rules as JSON, the list POST /v1/access/tokens takes: jsonencode([{ product = "postgres", resources = "*", actions = { read = "allow", delete = "ask" } }]). roll reads them; test them before they're applied with data.roll_access_check or roll token test.`},
			"expires_at":      schema.StringAttribute{Optional: true, Description: "When it stops working (RFC 3339); never when left out (the token policy may require one)."},
			"ip_allow":        schema.ListAttribute{Optional: true, ElementType: types.StringType, Description: "Client addresses or CIDRs it works from (any when left out)."},
			"rate_per_minute": schema.Int64Attribute{Optional: true, Description: "Requests a minute it may make, per node (no limit when left out).", Validators: []validator.Int64{int64validator.AtLeast(1)}},
			"ask_otherwise":   schema.BoolAttribute{Optional: true, Computed: true, Default: booldefault.StaticBool(false), Description: "What the rules don't allow asks a person instead of being refused."},
			"token":           schema.StringAttribute{Computed: true, Sensitive: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}, Description: "The token (rlt_…), answered once when it's made. Not known after an import."},
		},
	}
}

// ValidateConfig: rules is a JSON list (what's in it is roll's to judge).
func (r *accessTokenResource) ValidateConfig(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	var rules types.String
	if req.Config.GetAttribute(ctx, path.Root("rules"), &rules).HasError() {
		return
	}
	jsonList(&resp.Diagnostics, "rules", rules)
}

func (r *accessTokenResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	if c, ok := req.ProviderData.(*client); ok {
		r.c = c
	}
}

func (r *accessTokenResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), req.ID)...)
}

// jsonList checks that a JSON attribute, once known, holds a list.
func jsonList(d *diag.Diagnostics, name string, v types.String) {
	if v.IsNull() || v.IsUnknown() {
		return
	}
	var list []any
	if err := json.Unmarshal([]byte(v.ValueString()), &list); err != nil {
		d.AddAttributeError(path.Root(name), name, "a JSON list: jsonencode([{ … }])")
	}
}

// withoutNulls is a JSON value with every null member dropped: roll leaves out what isn't set.
func withoutNulls(v any) any {
	switch x := v.(type) {
	case map[string]any:
		for k, m := range x {
			if m == nil {
				delete(x, k)
			} else {
				x[k] = withoutNulls(m)
			}
		}
	case []any:
		for i := range x {
			x[i] = withoutNulls(x[i])
		}
	}
	return v
}

// jsonSame: whether two JSON texts say the same (key order, spacing and null members aside).
func jsonSame(a, b string) bool {
	var x, y any
	if json.Unmarshal([]byte(a), &x) != nil || json.Unmarshal([]byte(b), &y) != nil {
		return false
	}
	return jsonEqual(withoutNulls(x), withoutNulls(y))
}

// jsonKept is a JSON attribute as roll has it now: the state's own text while it says the same.
func jsonKept(state types.String, now json.RawMessage) types.String {
	if !state.IsNull() && jsonSame(state.ValueString(), string(now)) {
		return state
	}
	// As jsonencode writes it (keys sorted, no spaces), so an import plans as no change.
	var v any
	if json.Unmarshal(now, &v) != nil {
		return types.StringValue(string(now))
	}
	text, _ := json.Marshal(withoutNulls(v))
	return types.StringValue(string(text))
}

// accessDenied reports a call that didn't work, saying whose a 403 is.
func accessDenied(d *diag.Diagnostics, what, whose string, err error) {
	detail := err.Error()
	if e, ok := err.(*apiError); ok && e.status == http.StatusForbidden {
		detail += ": " + whose
	}
	d.AddError(what, detail)
}

const tokenMakers = "tokens are made with the operator's token (ROLL_TOKEN) or one with admin on access, which makes and changes only rules it covers"

func (r *accessTokenResource) path(id string) string {
	return "/v1/access/tokens/" + url.PathEscape(id)
}

func (r *accessTokenResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m accessTokenModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	body := map[string]any{"name": m.Name.ValueString(), "rules": json.RawMessage(m.Rules.ValueString()), "ask_otherwise": m.AskOtherwise.ValueBool()}
	if at := expiresMs(m.ExpiresAt, &resp.Diagnostics); at != nil {
		body["expires_at"] = *at
	}
	if ips := optStrings(ctx, m.IPAllow, &resp.Diagnostics); ips != nil {
		body["ip_allow"] = *ips
	}
	if n := int64OrNil(m.RatePerMinute); n != nil {
		body["rate_per_minute"] = *n
	}
	if resp.Diagnostics.HasError() {
		return
	}
	var made struct {
		Grant grantJSON `json:"grant"`
		Token string    `json:"token"`
	}
	if err := r.c.call(ctx, http.MethodPost, "/v1/access/tokens", body, &made); err != nil {
		accessDenied(&resp.Diagnostics, "creating the token", tokenMakers, err)
		return
	}
	m.ID, m.Token = types.StringValue(made.Grant.ID), types.StringValue(made.Token)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *accessTokenResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m accessTokenModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	var g struct {
		grantJSON
		AskOtherwise bool `json:"ask_otherwise"`
	}
	err := r.c.call(ctx, http.MethodGet, r.path(m.ID.ValueString()), nil, &g)
	if notFound(err) || (err == nil && (g.RevokedAt != nil || (g.ExpiresAt != nil && *g.ExpiresAt <= time.Now().UnixMilli()))) {
		resp.State.RemoveResource(ctx)
		return
	}
	if err != nil {
		accessDenied(&resp.Diagnostics, "reading the token", tokenMakers, err)
		return
	}
	rules, err := json.Marshal(g.Rules)
	if err != nil {
		resp.Diagnostics.AddError("reading the token's rules", err.Error())
		return
	}
	m.Name, m.Rules, m.AskOtherwise = types.StringValue(g.Name), jsonKept(m.Rules, rules), types.BoolValue(g.AskOtherwise)
	if was := expiresMs(m.ExpiresAt, &diag.Diagnostics{}); g.ExpiresAt == nil {
		m.ExpiresAt = types.StringNull()
	} else if was == nil || *was != *g.ExpiresAt {
		m.ExpiresAt = types.StringValue(time.UnixMilli(*g.ExpiresAt).UTC().Format(time.RFC3339))
	}
	m.IPAllow = listOf(g.IPAllow, m.IPAllow)
	m.RatePerMinute = types.Int64PointerValue(g.RatePerMinute)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *accessTokenResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var plan, state accessTokenModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &plan)...)
	resp.Diagnostics.Append(req.State.Get(ctx, &state)...)
	if resp.Diagnostics.HasError() {
		return
	}
	// The secret is the one it was made with (none after an import): a change never makes another.
	plan.ID, plan.Token = state.ID, state.Token
	change := map[string]any{}
	if !plan.Name.Equal(state.Name) {
		change["name"] = plan.Name.ValueString()
	}
	if !jsonSame(plan.Rules.ValueString(), state.Rules.ValueString()) {
		change["rules"] = json.RawMessage(plan.Rules.ValueString())
	}
	if !plan.ExpiresAt.Equal(state.ExpiresAt) {
		change["expires_at"] = expiresMs(plan.ExpiresAt, &resp.Diagnostics)
	}
	if !plan.IPAllow.Equal(state.IPAllow) {
		ips := optStrings(ctx, plan.IPAllow, &resp.Diagnostics)
		if ips == nil {
			ips = &[]string{}
		}
		change["ip_allow"] = *ips
	}
	if !plan.RatePerMinute.Equal(state.RatePerMinute) {
		change["rate_per_minute"] = int64OrNil(plan.RatePerMinute)
	}
	if !plan.AskOtherwise.Equal(state.AskOtherwise) {
		change["ask_otherwise"] = plan.AskOtherwise.ValueBool()
	}
	if resp.Diagnostics.HasError() {
		return
	}
	if len(change) > 0 {
		if err := r.c.call(ctx, http.MethodPatch, r.path(state.ID.ValueString()), change, nil); err != nil {
			accessDenied(&resp.Diagnostics, "changing the token", tokenMakers, err)
			return
		}
	}
	resp.Diagnostics.Append(resp.State.Set(ctx, plan)...)
}

func (r *accessTokenResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m accessTokenModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if err := r.c.call(ctx, http.MethodDelete, r.path(m.ID.ValueString()), nil, nil); err != nil && !notFound(err) {
		accessDenied(&resp.Diagnostics, "revoking the token", tokenMakers, err)
	}
}
