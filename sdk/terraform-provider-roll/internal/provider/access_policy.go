package provider

import (
	"context"
	"encoding/json"
	"net/http"

	"github.com/hashicorp/terraform-plugin-framework-validators/int64validator"
	"github.com/hashicorp/terraform-plugin-framework-validators/setvalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/booldefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/setdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/tfsdk"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// roll_access_policy: roll's rules for every token (docs/permissions.md, "Managing grants"),
// GET and PUT /v1/access/policy, one per server, the operator's.
type accessPolicyModel struct {
	ID                  types.String `tfsdk:"id"`
	MaxDays             types.Int64  `tfsdk:"max_days"`
	RequireExpiry       types.Bool   `tfsdk:"require_expiry"`
	MaxIdleDays         types.Int64  `tfsdk:"max_idle_days"`
	MaxRatePerMinute    types.Int64  `tfsdk:"max_rate_per_minute"`
	MaxTokensPerPerson  types.Int64  `tfsdk:"max_tokens_per_person"`
	ApprovePeople       types.Set    `tfsdk:"approve_people"`
	ApprovalRules       types.String `tfsdk:"approval_rules"`
	AgentsAsk           types.String `tfsdk:"agents_ask"`
	MCPLockdown         types.Bool   `tfsdk:"mcp_lockdown"`
	MCPReadOnly         types.Bool   `tfsdk:"mcp_read_only"`
	MCPRequireGrant     types.Bool   `tfsdk:"mcp_require_grant"`
	OAuthClients        types.List   `tfsdk:"oauth_clients"`
	ApprovalWaitMinutes types.Int64  `tfsdk:"approval_wait_minutes"`
	FlowGuard           types.String `tfsdk:"flow_guard"`
	FlowGuardActs       types.Set    `tfsdk:"flow_guard_acts"`
	Unusual             types.String `tfsdk:"unusual"`
	Never               types.String `tfsdk:"never"`
	ExemptAdmins        types.Bool   `tfsdk:"exempt_admins"`
	ReviewsEveryDays    types.Int64  `tfsdk:"reviews_every_days"`
}

const accessPolicyPath = "/v1/access/policy"

// roll's flow_guard_acts when its policy leaves it out (and leaves it out of its answer).
var flowGuardActsDefault = types.SetValueMust(types.StringType, []attr.Value{types.StringValue("delete")})

// The settings this resource writes, as roll's policy names them. One roll has that isn't here (a
// newer roll's) is left as it is. roll-access's tests/terraform_policy.rs fails when roll's policy
// has a setting this list doesn't, so a new one can't be written over unseen.
var accessPolicyKeys = []string{"max_days", "require_expiry", "max_idle_days", "max_rate_per_minute", "max_tokens_per_person", "approve_people", "approval_rules", "agents_ask", "mcp_lockdown", "mcp_read_only", "mcp_require_grant", "oauth_clients", "approval_wait_minutes", "never", "exempt_admins", "flow_guard", "flow_guard_acts", "unusual", "reviews"}

type accessPolicyResource struct{ c *client }

func newAccessPolicyResource() resource.Resource { return &accessPolicyResource{} }

func (r *accessPolicyResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_access_policy"
}

func (r *accessPolicyResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	flag := func(desc string) schema.BoolAttribute {
		return schema.BoolAttribute{Optional: true, Computed: true, Default: booldefault.StaticBool(false), Description: desc}
	}
	days := []validator.Int64{int64validator.AtLeast(1)}
	resp.Schema = schema.Schema{
		Description: "roll's rules for every token (docs/permissions.md, \"Managing grants\"): how long one may live, what waits for an admin, what needs several approvers, and what agents are held to. The operator's token. One per server owns every setting here: one left out is off. Destroying it leaves roll's policy as it is (turn a setting off by leaving it out and applying first). A token made, rotated or changed must fit; nothing existing is rewritten.",
		Attributes: map[string]schema.Attribute{
			"id":                    schema.StringAttribute{Computed: true, Description: "Always policy.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
			"max_days":              schema.Int64Attribute{Optional: true, Validators: days, Description: "The longest a token may live, in days from when it's made or changed (no limit when left out)."},
			"require_expiry":        flag("Every token expires."),
			"max_idle_days":         schema.Int64Attribute{Optional: true, Validators: days, Description: "A token not used for this many days stops working (never when left out)."},
			"max_rate_per_minute":   schema.Int64Attribute{Optional: true, Validators: []validator.Int64{int64validator.Between(1, 100000)}, Description: "The most requests a minute a token made or changed from now on may make (docs/permissions.md, \"Caps per person\"): a token asked for without a rate limit or with a higher one is refused, and a connection made through the consent screen gets this one. No cap when left out."},
			"max_tokens_per_person": schema.Int64Attribute{Optional: true, Validators: []validator.Int64{int64validator.Between(1, 100)}, Description: "The most live tokens and connections one person holds: the next one is refused (409) until they revoke one. roll's own cap, 100, when left out."},
			"approve_people":        schema.SetAttribute{Optional: true, ElementType: types.StringType, Description: "A person's token whose rules reach one of these actions (reveal, admin…) waits for an admin's approval."},
			"approval_rules":        schema.StringAttribute{Optional: true, Description: `What needs more than one approver, as JSON: jsonencode([{ product = "secrets", actions = ["reveal"], environments = ["production"], approvals = 2 }]) (docs/permissions.md, "Two-person approvals").`},
			"agents_ask":            schema.StringAttribute{Optional: true, Description: `What an agent asks a person for first, whatever its token allows, as JSON: jsonencode([{ product = "apps", actions = ["deploy"], environments = ["production"] }]).`},
			"mcp_lockdown":          flag("Every MCP connection made with a token or OAuth is in lockdown: what people who can't push wrote never reaches the model."),
			"mcp_read_only":         flag("Every MCP connection made with a token or OAuth sees and runs only tools that read."),
			"mcp_require_grant":     flag("roll's MCP server takes only tokens and OAuth connections, never the operator's token or an admin's session."),
			"oauth_clients":         schema.ListAttribute{Optional: true, ElementType: types.StringType, Description: "The OAuth clients that may connect (any when left out): a host (claude.ai, *.example.com), an exact https URL, localhost, an app's scheme (cursor:) or device."},
			"approval_wait_minutes": schema.Int64Attribute{Optional: true, Validators: []validator.Int64{int64validator.Between(1, 1440)}, Description: "How long a request that asks a person waits for one, in minutes (10 when left out)."},
			"flow_guard":            schema.StringAttribute{Optional: true, Computed: true, Default: stringdefault.StaticString("ask"), Validators: []validator.String{stringvalidator.OneOf("ask", "refuse", "off")}, Description: "What an agent's call that sends data out does once its token read outside text and private data in the last hour (docs/mcp.md, \"Flow guard\"): ask (a person; the default), refuse or off."},
			"flow_guard_acts":       schema.SetAttribute{Optional: true, Computed: true, ElementType: types.StringType, Default: setdefault.StaticValue(flowGuardActsDefault), Validators: []validator.Set{setvalidator.ValueStringsAre(stringvalidator.OneOf("write", "delete", "reveal", "deploy", "admin"))}, Description: "What else flow_guard holds (docs/mcp.md, \"Flow guard\"): an agent's call at one of these actions, once its token read outside text in the last hour, private data or not. [\"delete\"] when left out; [] holds nothing more; deploy and admin opt in."},
			"unusual":               schema.StringAttribute{Optional: true, Computed: true, Default: stringdefault.StaticString("alert"), Validators: []validator.String{stringvalidator.OneOf("alert", "ask")}, Description: "What a token's unusual request does (docs/permissions.md, \"Unusual behaviour\": its first use in 30 days of a product, an action or an upstream tool, or a spike against its own month): alert (the default) or ask, which also asks a person first."},
			"never":                 schema.StringAttribute{Optional: true, Description: `Guardrails: what nobody may do, whatever their token or role allows, admins included, as JSON: jsonencode([{ product = "postgres", resources = [{ project = "prj_live" }], actions = ["delete"] }]) (docs/permissions.md, "Guardrails"). Removing or changing one takes the operator's own token.`},
			"exempt_admins":         flag("Admins pass the guardrails too, as the operator's token does. Turning it on takes the operator's own token."),
			"reviews_every_days":    schema.Int64Attribute{Optional: true, Validators: []validator.Int64{int64validator.Between(1, 365)}, Description: "Access reviews (docs/permissions.md, \"Access reviews\"): each sponsor confirms the grants they sponsor every this many days, and one missed is suspended (off when left out). Turning them off and on again starts every clock afresh."},
		},
	}
}

func (r *accessPolicyResource) ValidateConfig(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	for _, name := range []string{"approval_rules", "agents_ask", "never"} {
		var v types.String
		if !req.Config.GetAttribute(ctx, path.Root(name), &v).HasError() {
			jsonList(&resp.Diagnostics, name, v)
		}
	}
}

func (r *accessPolicyResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	if c, ok := req.ProviderData.(*client); ok {
		r.c = c
	}
}

// body is the settings as roll takes them: every one of this resource's, set or off.
func (m *accessPolicyModel) body(ctx context.Context, d *diag.Diagnostics) map[string]any {
	b := map[string]any{"require_expiry": m.RequireExpiry.ValueBool(), "mcp_lockdown": m.MCPLockdown.ValueBool(), "mcp_read_only": m.MCPReadOnly.ValueBool(), "mcp_require_grant": m.MCPRequireGrant.ValueBool(), "exempt_admins": m.ExemptAdmins.ValueBool()}
	if g := m.FlowGuard.ValueString(); g != "" {
		b["flow_guard"] = g
	}
	if u := m.Unusual.ValueString(); u != "" {
		b["unusual"] = u
	}
	for k, v := range map[string]types.Int64{"max_days": m.MaxDays, "max_idle_days": m.MaxIdleDays, "max_rate_per_minute": m.MaxRatePerMinute, "max_tokens_per_person": m.MaxTokensPerPerson, "approval_wait_minutes": m.ApprovalWaitMinutes} {
		if !v.IsNull() {
			b[k] = v.ValueInt64()
		}
	}
	if !m.FlowGuardActs.IsNull() && !m.FlowGuardActs.IsUnknown() {
		acts := []string{}
		d.Append(m.FlowGuardActs.ElementsAs(ctx, &acts, false)...)
		b["flow_guard_acts"] = acts
	}
	if !m.ApprovePeople.IsNull() {
		actions := []string{}
		d.Append(m.ApprovePeople.ElementsAs(ctx, &actions, false)...)
		b["approve_people"] = actions
	}
	for k, v := range map[string]types.String{"approval_rules": m.ApprovalRules, "agents_ask": m.AgentsAsk, "never": m.Never} {
		if !v.IsNull() {
			b[k] = json.RawMessage(v.ValueString())
		}
	}
	if clients := optStrings(ctx, m.OAuthClients, d); clients != nil {
		b["oauth_clients"] = *clients
	}
	// When reviews started (`since`) is roll's: it keeps it while they stay on.
	if !m.ReviewsEveryDays.IsNull() {
		b["reviews"] = map[string]any{"every_days": m.ReviewsEveryDays.ValueInt64()}
	}
	return b
}

// fill reads roll's answer; `was` is the state's, whose JSON texts and empty lists are kept
// while roll's say the same.
func (m *accessPolicyModel) fill(v map[string]json.RawMessage, was *accessPolicyModel) {
	var flat map[string]any
	raw, _ := json.Marshal(v)
	_ = json.Unmarshal(raw, &flat)
	m.ID = types.StringValue("policy")
	m.MaxDays, m.MaxIdleDays, m.ApprovalWaitMinutes = jInt(flat, "max_days"), jInt(flat, "max_idle_days"), jInt(flat, "approval_wait_minutes")
	m.MaxRatePerMinute, m.MaxTokensPerPerson = jInt(flat, "max_rate_per_minute"), jInt(flat, "max_tokens_per_person")
	m.RequireExpiry, m.MCPLockdown, m.MCPReadOnly, m.MCPRequireGrant = jBool(flat, "require_expiry"), jBool(flat, "mcp_lockdown"), jBool(flat, "mcp_read_only"), jBool(flat, "mcp_require_grant")
	m.ExemptAdmins = jBool(flat, "exempt_admins")
	m.ReviewsEveryDays = types.Int64Null()
	if r, ok := flat["reviews"].(map[string]any); ok {
		m.ReviewsEveryDays = jInt(r, "every_days")
	}
	m.OAuthClients = jList(flat, "oauth_clients", was.OAuthClients)
	// roll leaves the default (ask) out of its answer.
	m.FlowGuard = types.StringValue("ask")
	if g, ok := flat["flow_guard"].(string); ok {
		m.FlowGuard = types.StringValue(g)
	}
	m.Unusual = types.StringValue("alert")
	if u, ok := flat["unusual"].(string); ok {
		m.Unusual = types.StringValue(u)
	}
	m.FlowGuardActs = flowGuardActsDefault
	if xs, ok := flat["flow_guard_acts"].([]any); ok {
		acts := []attr.Value{}
		for _, x := range xs {
			if s, ok := x.(string); ok {
				acts = append(acts, types.StringValue(s))
			}
		}
		m.FlowGuardActs = types.SetValueMust(types.StringType, acts)
	}
	actions := []attr.Value{}
	if xs, ok := flat["approve_people"].([]any); ok {
		for _, x := range xs {
			if s, ok := x.(string); ok {
				actions = append(actions, types.StringValue(s))
			}
		}
	}
	if len(actions) == 0 && was.ApprovePeople.IsNull() {
		m.ApprovePeople = types.SetNull(types.StringType)
	} else {
		m.ApprovePeople = types.SetValueMust(types.StringType, actions)
	}
	list := func(k string, was types.String) types.String {
		var xs []any
		if json.Unmarshal(v[k], &xs) != nil || (len(xs) == 0 && was.IsNull()) {
			return types.StringNull()
		}
		return jsonKept(was, v[k])
	}
	m.ApprovalRules, m.AgentsAsk, m.Never = list("approval_rules", was.ApprovalRules), list("agents_ask", was.AgentsAsk), list("never", was.Never)
}

const policyOwner = "roll's token policy is the operator's: use the operator's token (ROLL_TOKEN), not a scoped one"

// put writes `settings` over roll's policy as it is now, keeping any setting this resource
// doesn't know, and answers the policy roll kept.
func (r *accessPolicyResource) put(ctx context.Context, settings map[string]any, d *diag.Diagnostics) map[string]json.RawMessage {
	var now map[string]json.RawMessage
	if err := r.c.call(ctx, http.MethodGet, accessPolicyPath, nil, &now); err != nil {
		accessDenied(d, "reading roll's token policy", policyOwner, err)
		return nil
	}
	body := map[string]any{}
	for k, v := range now {
		body[k] = v
	}
	for _, k := range accessPolicyKeys {
		delete(body, k)
	}
	for k, v := range settings {
		body[k] = v
	}
	var kept map[string]json.RawMessage
	if err := r.c.call(ctx, http.MethodPut, accessPolicyPath, body, &kept); err != nil {
		accessDenied(d, "setting roll's token policy", policyOwner, err)
		return nil
	}
	return kept
}

func (r *accessPolicyResource) write(ctx context.Context, plan tfsdk.Plan, state *tfsdk.State, d *diag.Diagnostics) {
	var m accessPolicyModel
	d.Append(plan.Get(ctx, &m)...)
	body := m.body(ctx, d)
	if d.HasError() {
		return
	}
	kept := r.put(ctx, body, d)
	if kept == nil {
		return
	}
	was := m
	m.fill(kept, &was)
	// What was applied is what was planned: the JSON as the configuration wrote it.
	m.ApprovalRules, m.AgentsAsk, m.Never = was.ApprovalRules, was.AgentsAsk, was.Never
	d.Append(state.Set(ctx, m)...)
}

func (r *accessPolicyResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	r.write(ctx, req.Plan, &resp.State, &resp.Diagnostics)
}

func (r *accessPolicyResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	r.write(ctx, req.Plan, &resp.State, &resp.Diagnostics)
}

func (r *accessPolicyResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var was accessPolicyModel
	resp.Diagnostics.Append(req.State.Get(ctx, &was)...)
	var v map[string]json.RawMessage
	if err := r.c.call(ctx, http.MethodGet, accessPolicyPath, nil, &v); err != nil {
		accessDenied(&resp.Diagnostics, "reading roll's token policy", policyOwner, err)
		return
	}
	var m accessPolicyModel
	m.fill(v, &was)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

// Delete leaves roll's policy as it is: a destroy (a moved or deleted state, a renamed resource)
// never drops guardrails, turns reviews off or loosens anything else. Turning a setting off is a
// change the configuration says, applied before the resource goes.
func (r *accessPolicyResource) Delete(_ context.Context, _ resource.DeleteRequest, resp *resource.DeleteResponse) {
	resp.Diagnostics.AddWarning("roll's token policy is left as it is", "Destroying roll_access_policy only stops Terraform managing it: its settings, guardrails and access reviews stay on roll. To turn one off, leave it out of the configuration and apply before removing the resource.")
}

func (r *accessPolicyResource) ImportState(ctx context.Context, _ resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	resp.Diagnostics.Append(resp.State.SetAttribute(ctx, path.Root("id"), "policy")...)
}
