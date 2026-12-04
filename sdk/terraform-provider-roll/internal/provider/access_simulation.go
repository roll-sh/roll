package provider

import (
	"context"
	"encoding/json"
	"net/http"

	"github.com/hashicorp/terraform-plugin-framework-validators/datasourcevalidator"
	"github.com/hashicorp/terraform-plugin-framework/datasource"
	"github.com/hashicorp/terraform-plugin-framework/datasource/schema"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// roll_access_simulation: what a proposed change would do to the last days' requests
// (POST /v1/access/simulate, an admin's), so a plan can refuse a change that would cut off
// traffic: a token's new rules, or the policy's never, agents_ask, flow_guard or unusual. roll replays its
// own audit log through its own evaluator; nothing here decides anything.
type accessSimulationDataSource struct{ c *client }

type accessSimulationModel struct {
	Token    types.String `tfsdk:"token"`
	Rules    types.String `tfsdk:"rules"`
	Policy   types.String `tfsdk:"policy"`
	Days     types.Int64  `tfsdk:"days"`
	Max      types.Int64  `tfsdk:"max"`
	Replayed types.Int64  `tfsdk:"replayed"`
	Changed  types.Int64  `tfsdk:"changed"`
	Gained   types.Int64  `tfsdk:"gained"`
	Lost     types.Int64  `tfsdk:"lost"`
	May      types.Int64  `tfsdk:"may"`
	Capped   types.Bool   `tfsdk:"capped"`
	Rows     types.String `tfsdk:"rows"`
}

func newAccessSimulationDataSource() datasource.DataSource { return &accessSimulationDataSource{} }

func (d *accessSimulationDataSource) Metadata(_ context.Context, req datasource.MetadataRequest, resp *datasource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_access_simulation"
}

func (d *accessSimulationDataSource) Schema(_ context.Context, _ datasource.SchemaRequest, resp *datasource.SchemaResponse) {
	count := func(desc string) schema.Int64Attribute {
		return schema.Int64Attribute{Computed: true, Description: desc}
	}
	resp.Schema = schema.Schema{
		Description: "What a proposed change would do to the last days' requests, replayed through roll's own evaluator (an admin's; it changes nothing): assert lost == 0 in a postcondition so a plan that would cut off traffic fails. A token's new rules (token and rules), or a policy change (policy).",
		Attributes: map[string]schema.Attribute{
			"token":    schema.StringAttribute{Optional: true, Description: "The token whose rules change (tok_…), with rules."},
			"rules":    schema.StringAttribute{Optional: true, Description: "Its new rules, as JSON (roll_token's rules)."},
			"policy":   schema.StringAttribute{Optional: true, Description: "A policy change, as JSON: any of never, agents_ask, flow_guard and unusual, each replacing the policy's."},
			"days":     schema.Int64Attribute{Optional: true, Description: "Days of requests to replay (1-90; 7 when left out)."},
			"max":      schema.Int64Attribute{Optional: true, Description: "Requests to read at most (5,000 when left out)."},
			"replayed": count("Requests replayed."),
			"changed":  count("Requests whose decision would differ."),
			"gained":   count("Requests that would go through that didn't."),
			"lost":     count("Requests that went through and would be refused or asked."),
			"may":      count("Requests whose decision turns on what the audit log didn't keep (a body, a path's environment, a call's arguments)."),
			"capped":   schema.BoolAttribute{Computed: true, Description: "More requests in the window than were read."},
			"rows":     schema.StringAttribute{Computed: true, Description: "Each changed request, as JSON: audit_id, at, grant, route, resource, action, was, would_be and the rules that decide. Never a value."},
		},
	}
}

func (d *accessSimulationDataSource) ConfigValidators(context.Context) []datasource.ConfigValidator {
	return []datasource.ConfigValidator{
		datasourcevalidator.ExactlyOneOf(path.MatchRoot("rules"), path.MatchRoot("policy")),
		datasourcevalidator.RequiredTogether(path.MatchRoot("token"), path.MatchRoot("rules")),
	}
}

func (d *accessSimulationDataSource) Configure(_ context.Context, req datasource.ConfigureRequest, _ *datasource.ConfigureResponse) {
	if c, ok := req.ProviderData.(*client); ok {
		d.c = c
	}
}

func (d *accessSimulationDataSource) Read(ctx context.Context, req datasource.ReadRequest, resp *datasource.ReadResponse) {
	var m accessSimulationModel
	resp.Diagnostics.Append(req.Config.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	body := map[string]any{}
	for k, v := range map[string]types.String{"rules": m.Rules, "policy": m.Policy} {
		if v.IsNull() {
			continue
		}
		if !json.Valid([]byte(v.ValueString())) {
			resp.Diagnostics.AddAttributeError(path.Root(k), k, "JSON: jsonencode(…)")
			return
		}
		body[k] = json.RawMessage(v.ValueString())
	}
	if !m.Token.IsNull() {
		body["token"] = m.Token.ValueString()
	}
	if !m.Days.IsNull() {
		body["days"] = m.Days.ValueInt64()
	}
	if !m.Max.IsNull() {
		body["max"] = m.Max.ValueInt64()
	}
	var v map[string]any
	if err := d.c.call(ctx, http.MethodPost, "/v1/access/simulate", body, &v); err != nil {
		accessDenied(&resp.Diagnostics, "replaying recent requests against the change", "simulating a change is an admin's: it reads every token's recent requests", err)
		return
	}
	totals, _ := v["totals"].(map[string]any)
	m.Replayed, m.Changed, m.Gained, m.Lost, m.May = jInt(totals, "replayed"), jInt(totals, "changed"), jInt(totals, "gained"), jInt(totals, "lost"), jInt(totals, "may")
	m.Capped = jBool(v, "capped")
	rows, _ := json.Marshal(v["rows"])
	m.Rows = types.StringValue(string(rows))
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}
