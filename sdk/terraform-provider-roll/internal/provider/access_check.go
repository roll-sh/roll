package provider

import (
	"context"
	"encoding/json"
	"net/http"

	"github.com/hashicorp/terraform-plugin-framework-validators/boolvalidator"
	"github.com/hashicorp/terraform-plugin-framework-validators/datasourcevalidator"
	"github.com/hashicorp/terraform-plugin-framework/datasource"
	"github.com/hashicorp/terraform-plugin-framework/datasource/schema"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// roll_access_check: what roll's evaluator would decide for a request, without running it
// (POST /v1/access/check), so a plan can assert it: a token's by its id, or rules nobody holds
// yet. roll is the only judge; nothing here matches a rule.
type accessCheckDataSource struct{ c *client }

type accessCheckModel struct {
	Method       types.String `tfsdk:"method"`
	Path         types.String `tfsdk:"path"`
	Body         types.String `tfsdk:"body"`
	Headers      types.Map    `tfsdk:"headers"`
	Token        types.String `tfsdk:"token"`
	Rules        types.String `tfsdk:"rules"`
	AskOtherwise types.Bool   `tfsdk:"ask_otherwise"`
	Decision     types.String `tfsdk:"decision"`
	Product      types.String `tfsdk:"product"`
	Action       types.String `tfsdk:"action"`
	Resource     types.String `tfsdk:"resource"`
	Route        types.String `tfsdk:"route"`
	Why          types.String `tfsdk:"why"`
}

func newAccessCheckDataSource() datasource.DataSource { return &accessCheckDataSource{} }

func (d *accessCheckDataSource) Metadata(_ context.Context, req datasource.MetadataRequest, resp *datasource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_access_check"
}

func (d *accessCheckDataSource) Schema(_ context.Context, _ datasource.SchemaRequest, resp *datasource.SchemaResponse) {
	answered := func(desc string) schema.StringAttribute {
		return schema.StringAttribute{Computed: true, Description: desc}
	}
	resp.Schema = schema.Schema{
		Description: "What roll would decide for a request (allow, ask or deny), without running it: assert it in a postcondition or a check block, so a plan that grants too much fails. With rules, the decision a token made with them would get, before anyone makes it; with token, that token's (the operator's token asks); with neither, the provider's own.",
		Attributes: map[string]schema.Attribute{
			"method":        schema.StringAttribute{Required: true, Description: "The request's method (GET, DELETE…)."},
			"path":          schema.StringAttribute{Required: true, Description: "Its path, with its query: /v1/projects/prj_x."},
			"body":          schema.StringAttribute{Optional: true, Description: "Its JSON body, when the decision reads it (SQL, a copy): jsonencode({ … })."},
			"headers":       schema.MapAttribute{Optional: true, ElementType: types.StringType, Description: "Request headers that decide it (x-roll-project on a create)."},
			"token":         schema.StringAttribute{Optional: true, Description: "The token whose decision it is (tok_…)."},
			"rules":         schema.StringAttribute{Optional: true, Description: "Rules to decide by, as JSON (roll_token's rules): the operator's any, a token's only rules within its own. Never stored."},
			"ask_otherwise": schema.BoolAttribute{Optional: true, Description: "With rules: what they don't allow asks instead of being refused.", Validators: []validator.Bool{boolvalidator.AlsoRequires(path.MatchRoot("rules"))}},
			"decision":      answered("allow, ask or deny."),
			"product":       answered("The product the request is one of."),
			"action":        answered("The action it was decided as (read, write, delete…)."),
			"resource":      answered("The resource it's about, when the rules reach it."),
			"route":         answered("The route it matched: DELETE /v1/projects/{id}."),
			"why":           answered("roll's reason, when it gives one."),
		},
	}
}

func (d *accessCheckDataSource) ConfigValidators(context.Context) []datasource.ConfigValidator {
	return []datasource.ConfigValidator{datasourcevalidator.Conflicting(path.MatchRoot("token"), path.MatchRoot("rules"))}
}

func (d *accessCheckDataSource) Configure(_ context.Context, req datasource.ConfigureRequest, _ *datasource.ConfigureResponse) {
	if c, ok := req.ProviderData.(*client); ok {
		d.c = c
	}
}

func (d *accessCheckDataSource) Read(ctx context.Context, req datasource.ReadRequest, resp *datasource.ReadResponse) {
	var m accessCheckModel
	resp.Diagnostics.Append(req.Config.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	body := map[string]any{"method": m.Method.ValueString(), "path": m.Path.ValueString()}
	for k, v := range map[string]types.String{"body": m.Body, "rules": m.Rules} {
		if v.IsNull() {
			continue
		}
		if !json.Valid([]byte(v.ValueString())) {
			resp.Diagnostics.AddAttributeError(path.Root(k), k, "JSON: jsonencode(…)")
			return
		}
		body[k] = json.RawMessage(v.ValueString())
	}
	if !m.Headers.IsNull() {
		headers := map[string]string{}
		resp.Diagnostics.Append(m.Headers.ElementsAs(ctx, &headers, false)...)
		body["headers"] = headers
	}
	if !m.Token.IsNull() {
		body["token"] = m.Token.ValueString()
	}
	if m.AskOtherwise.ValueBool() {
		body["ask_otherwise"] = true
	}
	if resp.Diagnostics.HasError() {
		return
	}
	var v map[string]any
	if err := d.c.call(ctx, http.MethodPost, "/v1/access/check", body, &v); err != nil {
		accessDenied(&resp.Diagnostics, "asking roll what it would decide", "a token checks itself and rules within its own; another token's decision is the operator's to ask", err)
		return
	}
	m.Decision, m.Product, m.Action, m.Resource, m.Route, m.Why = jStr(v, "decision"), jStr(v, "product"), jStr(v, "action"), jStr(v, "resource"), jStr(v, "route"), jStr(v, "why")
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}
