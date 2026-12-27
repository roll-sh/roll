package provider

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/url"
	"strings"

	"github.com/hashicorp/terraform-plugin-framework-validators/stringvalidator"
	"github.com/hashicorp/terraform-plugin-framework/attr"
	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/boolplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/float64planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/int64planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/listdefault"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/listplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/mapplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/stringplanmodifier"
	"github.com/hashicorp/terraform-plugin-framework/schema/validator"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// roll previews as code (docs/previews.md, "HTTP API"): a project's rules
// (`/v1/previews/projects/{project}/settings`), its bypass secret for CI and its deploy hooks.

func previewsAt(project, rest string) string {
	return "/v1/previews/projects/" + url.PathEscape(project) + "/" + rest
}

// ── roll_preview_settings ──

type ruleKind int

const (
	kBool ruleKind = iota
	kInt
	kFloat
	kString
	kList   // list(string)
	kMap    // map(string)
	kMapMap // map(map(string))
)

// previewRule is one of the API's `Settings` fields that has a typed attribute of the same name.
type previewRule struct {
	name  string
	kind  ruleKind
	desc  string
	oneOf []string
}

// The rules that have attributes of their own: the stable ones, scalars, lists and maps. The
// rest (github, checks, secrets, seed, release, teardown, flags, data_at…) go in `settings` as JSON.
var previewRules = []previewRule{
	{"enabled", kBool, "Whether the project's changes get previews.", nil},
	{"branches", kList, "Globs on a change's branch ([\"*\"]: every branch).", nil},
	{"drafts", kBool, "Previews for draft changes too.", nil},
	{"manual", kBool, "Only changes whose title asks ([preview]) get one.", nil},
	{"paths", kList, "What a change must touch (gitignore-style); empty: anything.", nil},
	{"ignore_paths", kList, "Touching only these doesn't count.", nil},
	{"skip_authors", kList, "Globs on who opened a change (\"*[bot]\"): no preview unless asked.", nil},
	{"resources", kMap, "\"<kind>:<ref>\" → branch, schema or skip; a resource left out gets data's mode.", nil},
	{"data", kString, "The default mode of the project's resources in a preview.", []string{"branch", "schema"}},
	{"reset_every_hours", kInt, "Re-branch every resource from its parent this often (0: never).", nil},
	{"sleep_after_s", kInt, "Idle seconds before a preview's services sleep (60–604800).", nil},
	{"ttl_hours", kInt, "Hours a preview lives without a new head (1–2160).", nil},
	{"max_previews", kInt, "The project's previews at once (1–500).", nil},
	{"max_bytes", kInt, "The bytes a preview's data may take.", nil},
	{"max_usd_month", kFloat, "What the project's previews may cost in a month, in USD (0: no cap); past it, new previews wait.", nil},
	{"access", kString, "Who may open a preview's URLs: link (its link), team (people signed in to roll who may open the project) or public.", []string{"link", "team", "public"}},
	{"visual_review", kString, "The roll/visual review; required also blocks landing in roll.", []string{"off", "check", "required"}},
	{"regressions", kString, "roll/regressions against main's preview: posted (check), or a blocker (required).", []string{"off", "check", "required"}},
	{"browser_checks", kString, "Production's browser checks on each head: shown (report), a status (check), or also a blocker (required).", []string{"report", "check", "required"}},
	{"notes", kString, "Open notes on a change's preview: a roll/notes status (check), and also a blocker (required).", []string{"off", "check", "required"}},
	{"release_checks", kString, "The release rehearsed on today's data at every head (check), and a blocker (required). Needs settings' release.", []string{"off", "check", "required"}},
	{"mail", kString, "Services' mail to roll's catcher, never delivered (catch), or the project's own mail settings (deliver).", []string{"catch", "deliver"}},
	{"traces", kBool, "roll.toml services get the OpenTelemetry SDK's variables.", nil},
	{"egress", kString, "What its services' code may reach: anything (open), or only roll's products (roll).", []string{"open", "roll"}},
	{"egress_hosts", kList, "With egress (or egress_forks) roll: hosts outside roll still reachable through its egress proxy (api.stripe.com, *.sentry.io; at most 20).", nil},
	{"egress_forks", kString, "What a fork's preview reaches when egress is open.", []string{"roll", "open"}},
	{"data_forks", kString, "A fork's preview's data: its structure without rows (schema), or what the project's own get (same).", []string{"schema", "same"}},
	{"feedback", kBool, "A feedback button on its pages for people who came in through roll.", nil},
	{"note_mail", kBool, "Mail about notes to the change's and the note's authors.", nil},
	{"oidc_audiences", kList, "Clouds a trusted preview's own services may have roll's OIDC token for (at most 5).", nil},
	{"warm", kBool, "Wake the change's services as soon as a new head is deployed.", nil},
	{"crons", kBool, "roll apps' crons and scheduled commands run on their schedule in previews.", nil},
	{"rehearse_when_queued", kBool, "When a change is queued to land, its release rehearsed on today's data.", nil},
	{"replay_auto", kBool, "A risky trusted change's preview is asked the requests it and main's served lately, once at each head, and their answers compared (on by default).", nil},
	{"replay_writes", kBool, "Trusted previews' writes kept with their bodies (sealed) so they can be replayed.", nil},
	{"masking", kMapMap, "Masks, by resource (\"postgres:<ref>\", \"nosql:<ref>\", \"search:<ref>\") → {\"schema.table.column\": rule}: what a preview's copy of the data reads instead of the parent's values (docs/previews.md, \"Masked columns\").", nil},
}

// What the API leaves out of a settings answer when it's a default that isn't "nothing", by path.
var previewDefaults = map[string]any{"checks.story_runs": json.Number("1")}

// checkKeys are the API's `checks` rules, which were `github`'s until 2026-12: roll still reads
// `github.<key>` as `checks.<key>`, and so does this provider's comparison with roll's answer.
var checkKeys = []string{"screenshot", "baseline", "pages", "hide", "budget", "visual_threshold", "widths", "openapi", "endpoints", "states", "browsers", "flow_browsers", "storybook", "story_runs", "modes", "login", "logins", "browser_paths"}

// upgradeChecks is a settings object as roll reads it: each check rule under github moved to
// checks, where checks doesn't name it too (checks's is kept). `o` isn't changed.
func upgradeChecks(o map[string]any) map[string]any {
	gh, ok := o["github"].(map[string]any)
	if !ok {
		return o
	}
	checks, ok := o["checks"].(map[string]any)
	if !ok && o["checks"] != nil {
		return o
	}
	out, ghOut, checksOut := map[string]any{}, map[string]any{}, map[string]any{}
	for k, v := range o {
		out[k] = v
	}
	for k, v := range checks {
		checksOut[k] = v
	}
	for k, v := range gh {
		ghOut[k] = v
	}
	moved := false
	for _, k := range checkKeys {
		if v, ok := ghOut[k]; ok {
			delete(ghOut, k)
			if _, set := checksOut[k]; !set {
				checksOut[k] = v
			}
			moved = true
		}
	}
	if !moved {
		return o
	}
	out["github"], out["checks"] = ghOut, checksOut
	return out
}

// oldCheckKeys are the check rules `o` names under github, by their old names.
func oldCheckKeys(o map[string]any) []string {
	gh, _ := o["github"].(map[string]any)
	var old []string
	for _, k := range checkKeys {
		if _, ok := gh[k]; ok {
			old = append(old, "github."+k)
		}
	}
	return old
}

// previewSettingsBack is settings after a read (readBackJSON), with the check rules' old names
// compared with roll's answer as roll reads them: under checks.
func previewSettingsBack(had types.String, got json.RawMessage) types.String {
	want, err := jsonObject(had)
	if err != nil || want == nil {
		return had
	}
	up, err := json.Marshal(upgradeChecks(want))
	if err != nil {
		return had
	}
	back := readBackJSON(types.StringValue(string(up)), got, previewDefaults)
	if back.ValueString() == string(up) {
		return had
	}
	return back
}

type previewSettingsResource struct{ c *client }

func newPreviewSettingsResource() resource.Resource { return &previewSettingsResource{} }

func (r *previewSettingsResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_preview_settings"
}

var mapOfMaps = types.MapType{ElemType: types.StringType}

func (r *previewSettingsResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	attrs := map[string]schema.Attribute{
		"id":      schema.StringAttribute{Computed: true, Description: "The project's id.", PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}},
		"project": schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace(), stringplanmodifier.UseStateForUnknown()}, Description: "prj_…; the provider's project when left out."},
		"env": schema.MapAttribute{Optional: true, Sensitive: true, ElementType: types.StringType,
			Description: "Variables every service gets: a value, or a roll://ENV[/folder]/KEY reference. Replaced whole. Sealed at rest by roll; left out, roll's are kept and none are read into the state."},
		"env_for": schema.MapAttribute{Optional: true, Sensitive: true, ElementType: mapOfMaps,
			Description: "Branch glob → variables, over env and under a preview's own. Replaced whole; left out, roll's are kept."},
		"settings": schema.StringAttribute{Optional: true, PlanModifiers: []planmodifier.String{sameJSONText{}},
			Description: "Any other rule the API's Settings has, as jsonencode({...}): github, checks, secrets, seed, release, teardown, flags, data_at, bypass_issuers… Objects merge into roll's (github = { comment = false } leaves its other keys); only the keys named here are Terraform's. checks.login and replay_login have attributes of their own. The check rules under github (github.screenshot…) are their old names, still read as checks's (deprecated)."},
		"checks_login": schema.StringAttribute{Optional: true, Sensitive: true, PlanModifiers: []planmodifier.String{sameJSONText{}},
			Description: "The app's sign-in before a screenshot run, jsonencode({ page, steps }) (checks.login). A type step's text that isn't a $NAME is sealed by roll and answered as ***: the state keeps what was written, and a change made elsewhere shows where roll can tell. jsonencode(null): no sign-in."},
		"github_login": schema.StringAttribute{Optional: true, Sensitive: true, PlanModifiers: []planmodifier.String{sameJSONText{}},
			DeprecationMessage: "The sign-in is roll's checks.login now (it was github.login): set checks_login. github_login is still written there.",
			Description:        "Deprecated: checks_login, its old name."},
		"replay_login": schema.StringAttribute{Optional: true, Sensitive: true, PlanModifiers: []planmodifier.String{sameJSONText{}},
			Description: "The request a replay signs in with first, jsonencode({ path, body, service, method, bearer }). A body value that isn't a $NAME or a roll:// reference is sealed by roll and answered as ***: the state keeps what was written. jsonencode(null): replays are signed out."},
	}
	for _, rule := range previewRules {
		desc := rule.desc + " Left out: roll's is kept."
		switch rule.kind {
		case kBool:
			attrs[rule.name] = schema.BoolAttribute{Optional: true, Computed: true, Description: desc, PlanModifiers: []planmodifier.Bool{boolplanmodifier.UseStateForUnknown()}}
		case kInt:
			attrs[rule.name] = schema.Int64Attribute{Optional: true, Computed: true, Description: desc, PlanModifiers: []planmodifier.Int64{int64planmodifier.UseStateForUnknown()}}
		case kFloat:
			attrs[rule.name] = schema.Float64Attribute{Optional: true, Computed: true, Description: desc, PlanModifiers: []planmodifier.Float64{float64planmodifier.UseStateForUnknown()}}
		case kString:
			a := schema.StringAttribute{Optional: true, Computed: true, Description: desc, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}}
			if rule.oneOf != nil {
				a.Validators = []validator.String{stringvalidator.OneOf(rule.oneOf...)}
			}
			attrs[rule.name] = a
		case kList:
			attrs[rule.name] = schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType, Description: desc, PlanModifiers: []planmodifier.List{listplanmodifier.UseStateForUnknown()}}
		case kMap, kMapMap:
			var elem attr.Type = types.StringType
			if rule.kind == kMapMap {
				elem = mapOfMaps
			}
			attrs[rule.name] = schema.MapAttribute{Optional: true, Computed: true, ElementType: elem, Description: desc + " Replaced whole.", PlanModifiers: []planmodifier.Map{mapplanmodifier.UseStateForUnknown()}}
		}
	}
	resp.Schema = schema.Schema{
		Description: "A project's preview rules (docs/previews.md, \"Settings\"), one resource per project. An attribute left out keeps roll's value. Destroying it turns previews off and leaves the other rules. Imported by prj_… (env, env_for, settings and the sign-ins aren't read in: set them again).",
		Attributes:  attrs,
	}
}

func (r *previewSettingsResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	r.c = configure(req)
}

// Keys of `settings` that have an attribute of their own.
func previewOwned() map[string]string {
	owned := map[string]string{"env": "env", "env_for": "env_for", "replay_login": "replay_login"}
	for _, rule := range previewRules {
		owned[rule.name] = rule.name
	}
	return owned
}

func (r *previewSettingsResource) ValidateConfig(ctx context.Context, req resource.ValidateConfigRequest, resp *resource.ValidateConfigResponse) {
	var s types.String
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("settings"), &s)...)
	o := checkJSONObject(&resp.Diagnostics, "settings", s, previewOwned())
	for _, under := range []string{"github", "checks"} {
		if rules, ok := o[under].(map[string]any); ok {
			if _, ok := rules["login"]; ok {
				resp.Diagnostics.AddAttributeError(path.Root("settings"), "settings", under+".login has an attribute of its own: set checks_login")
			}
		}
	}
	if old := oldCheckKeys(o); len(old) > 0 {
		resp.Diagnostics.AddAttributeWarning(path.Root("settings"), "the check rules are under checks now",
			strings.Join(old, ", ")+": roll reads these old names as checks's (github.screenshot is checks.screenshot), and checks's wins where both are set. Move them under checks.")
	}
	var checksLogin, githubLogin types.String
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("checks_login"), &checksLogin)...)
	resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root("github_login"), &githubLogin)...)
	if !checksLogin.IsNull() && !githubLogin.IsNull() {
		resp.Diagnostics.AddAttributeError(path.Root("github_login"), "github_login", "github_login is checks_login's old name: set only checks_login")
	}
	for _, name := range []string{"checks_login", "github_login", "replay_login"} {
		var v types.String
		resp.Diagnostics.Append(req.Config.GetAttribute(ctx, path.Root(name), &v)...)
		if v.IsNull() || v.IsUnknown() {
			continue
		}
		if x, err := jsonValue(v.ValueString()); err != nil {
			resp.Diagnostics.AddAttributeError(path.Root(name), name, "jsonencode({...}) or jsonencode(null): "+err.Error())
		} else if _, ok := x.(map[string]any); !ok && x != nil {
			resp.Diagnostics.AddAttributeError(path.Root(name), name, "a JSON object, or null")
		}
	}
}

type attrGetter func(context.Context, path.Path, any) diag.Diagnostics

// ruleValue is one rule's attribute as the framework holds it.
func ruleValue(ctx context.Context, get attrGetter, rule previewRule, d *diag.Diagnostics) attr.Value {
	at := path.Root(rule.name)
	var v attr.Value
	switch rule.kind {
	case kBool:
		var x types.Bool
		d.Append(get(ctx, at, &x)...)
		v = x
	case kInt:
		var x types.Int64
		d.Append(get(ctx, at, &x)...)
		v = x
	case kFloat:
		var x types.Float64
		d.Append(get(ctx, at, &x)...)
		v = x
	case kString:
		var x types.String
		d.Append(get(ctx, at, &x)...)
		v = x
	case kList:
		var x types.List
		d.Append(get(ctx, at, &x)...)
		v = x
	default:
		var x types.Map
		d.Append(get(ctx, at, &x)...)
		v = x
	}
	return v
}

// attrJSON is an attribute's value as the API takes it.
func attrJSON(v attr.Value) any {
	switch x := v.(type) {
	case types.Bool:
		return x.ValueBool()
	case types.Int64:
		return x.ValueInt64()
	case types.Float64:
		return x.ValueFloat64()
	case types.String:
		return x.ValueString()
	case types.List:
		out := []any{}
		for _, e := range x.Elements() {
			out = append(out, attrJSON(e))
		}
		return out
	case types.Map:
		out := map[string]any{}
		for k, e := range x.Elements() {
			out[k] = attrJSON(e)
		}
		return out
	}
	return nil
}

func strMap(x any) types.Map {
	m, _ := x.(map[string]any)
	elems := map[string]attr.Value{}
	for k, v := range m {
		s, _ := v.(string)
		elems[k] = types.StringValue(s)
	}
	return types.MapValueMust(types.StringType, elems)
}

// jsonAttr is the API's value of a rule as its attribute. A list or map the API leaves out is
// empty.
func jsonAttr(kind ruleKind, x any) attr.Value {
	switch kind {
	case kBool:
		b, _ := x.(bool)
		return types.BoolValue(b)
	case kInt:
		n, _ := x.(json.Number)
		i, _ := n.Int64()
		return types.Int64Value(i)
	case kFloat:
		n, _ := x.(json.Number)
		f, _ := n.Float64()
		return types.Float64Value(f)
	case kString:
		s, _ := x.(string)
		return types.StringValue(s)
	case kList:
		xs, _ := x.([]any)
		elems := []attr.Value{}
		for _, e := range xs {
			s, _ := e.(string)
			elems = append(elems, types.StringValue(s))
		}
		return types.ListValueMust(types.StringType, elems)
	case kMap:
		return strMap(x)
	}
	m, _ := x.(map[string]any)
	elems := map[string]attr.Value{}
	for k, v := range m {
		elems[k] = strMap(v)
	}
	return types.MapValueMust(mapOfMaps, elems)
}

// previewAnswer is a settings answer, decoded and as it came.
type previewAnswer struct {
	raw json.RawMessage
	v   map[string]any
}

func (a *previewAnswer) UnmarshalJSON(b []byte) error {
	a.raw = append(json.RawMessage(nil), b...)
	dec := json.NewDecoder(bytes.NewReader(b))
	dec.UseNumber()
	return dec.Decode(&a.v)
}

// typedLiteral: a typed or body value of its own (not a $NAME), which roll answers as ***.
func typedLiteral(t string) bool {
	if !strings.HasPrefix(t, "$") || len(t) < 2 || len(t) > 65 || t[1] >= '0' && t[1] <= '9' {
		return t != ""
	}
	for _, b := range []byte(t[1:]) {
		if !(b >= 'A' && b <= 'Z' || b >= '0' && b <= '9' || b == '_') {
			return true
		}
	}
	return false
}

const masked = "***"

// maskedLogin is checks_login as roll answers it: each type step's text of its own as ***.
func maskedLogin(v any) any {
	o, ok := v.(map[string]any)
	if !ok {
		return v
	}
	out := map[string]any{}
	for k, x := range o {
		out[k] = x
	}
	steps, _ := o["steps"].([]any)
	shown := make([]any, len(steps))
	for i, s := range steps {
		shown[i] = s
		step, _ := s.(map[string]any)
		if t, ok := step["type"].([]any); ok && len(t) == 2 {
			if text, ok := t[1].(string); ok && typedLiteral(text) {
				shown[i] = map[string]any{"type": []any{t[0], masked}}
			}
		}
	}
	if steps != nil {
		out["steps"] = shown
	}
	return out
}

// maskedBody is replay_login's body as roll answers it: each value that isn't a $NAME or a
// roll:// reference as ***.
func maskedBody(v any) any {
	switch x := v.(type) {
	case map[string]any:
		out := map[string]any{}
		for k, e := range x {
			out[k] = maskedBody(e)
		}
		return out
	case []any:
		out := make([]any, len(x))
		for i, e := range x {
			out[i] = maskedBody(e)
		}
		return out
	case string:
		if strings.HasPrefix(x, "roll://") || strings.HasPrefix(x, "$") && !typedLiteral(x) {
			return x
		}
	}
	return masked
}

func maskedReplay(v any) any {
	o, ok := v.(map[string]any)
	if !ok {
		return v
	}
	out := map[string]any{}
	for k, x := range o {
		out[k] = x
	}
	if b, ok := o["body"]; ok {
		out["body"] = maskedBody(b)
	}
	return out
}

// readBackSealed is a sign-in's attribute after a read: what was written while roll's masked
// answer is what that writes, else roll's answer (a change made elsewhere, which the next apply
// writes back). The state never holds roll's *** for a value it had.
func readBackSealed(had types.String, got any, mask func(any) any, defaults map[string]any) types.String {
	if had.IsNull() || had.IsUnknown() {
		return had
	}
	want, err := jsonValue(had.ValueString())
	if err != nil {
		return had
	}
	if want == nil && got == nil || want != nil && got != nil && holdsJSON(mask(want), got, "", defaults) {
		return had
	}
	b, _ := json.Marshal(got)
	return types.StringValue(string(b))
}

// readBackVars is env or env_for after a read: roll answers them as written.
func readBackVars(had types.Map, got attr.Value) types.Map {
	if had.IsNull() || had.IsUnknown() || sameJSON(attrJSON(had), attrJSON(got)) {
		return had
	}
	return got.(types.Map)
}

func (r *previewSettingsResource) write(ctx context.Context, config, plan attrGetter, state interface {
	SetAttribute(context.Context, path.Path, any) diag.Diagnostics
}, d *diag.Diagnostics) {
	var proj types.String
	d.Append(plan(ctx, path.Root("project"), &proj)...)
	p, ok := project(r.c, proj)
	if !ok {
		d.AddError("which project?", "set project here or on the provider (ROLL_PROJECT)")
	}
	if d.HasError() {
		return
	}
	body := map[string]any{}
	values := map[string]attr.Value{}
	for _, rule := range previewRules {
		if v := ruleValue(ctx, config, rule, d); !v.IsNull() && !v.IsUnknown() {
			body[rule.name], values[rule.name] = attrJSON(v), v
		}
	}
	var settings, checksLogin, githubLogin, replayLogin types.String
	var env, envFor types.Map
	// The plan's: the state's own text where the configuration's means the same (sameJSONText).
	d.Append(plan(ctx, path.Root("settings"), &settings)...)
	d.Append(plan(ctx, path.Root("checks_login"), &checksLogin)...)
	d.Append(plan(ctx, path.Root("github_login"), &githubLogin)...)
	d.Append(plan(ctx, path.Root("replay_login"), &replayLogin)...)
	d.Append(plan(ctx, path.Root("env"), &env)...)
	d.Append(plan(ctx, path.Root("env_for"), &envFor)...)
	if d.HasError() {
		return
	}
	more, err := jsonObject(settings)
	if err != nil {
		d.AddAttributeError(path.Root("settings"), "settings", err.Error())
		return
	}
	for k, v := range more {
		body[k] = v
	}
	// The sign-in, by its name or its old one (github_login), goes to checks.login.
	for _, l := range []types.String{checksLogin, githubLogin} {
		if l.IsNull() {
			continue
		}
		login, _ := jsonValue(l.ValueString())
		checks, ok := body["checks"].(map[string]any)
		if !ok {
			checks = map[string]any{}
		}
		checks["login"], body["checks"] = login, checks
	}
	if !replayLogin.IsNull() {
		body["replay_login"], _ = jsonValue(replayLogin.ValueString())
	}
	if !env.IsNull() {
		body["env"] = attrJSON(env)
	}
	if !envFor.IsNull() {
		body["env_for"] = attrJSON(envFor)
	}
	var got previewAnswer
	if err := r.c.call(ctx, http.MethodPut, previewsAt(p, "settings"), body, &got); err != nil {
		d.AddError("setting the project's preview rules", err.Error())
		return
	}
	if w, _ := got.v["warnings"].([]any); len(w) > 0 {
		for _, x := range w {
			d.AddAttributeWarning(path.Root("settings"), "roll kept checks's rule", fmt.Sprint(x))
		}
	}
	d.Append(state.SetAttribute(ctx, path.Root("project"), p)...)
	d.Append(state.SetAttribute(ctx, path.Root("id"), p)...)
	// What was written is what's in the state; the rest is roll's answer.
	for _, rule := range previewRules {
		v, ok := values[rule.name]
		if !ok {
			v = jsonAttr(rule.kind, got.v[rule.name])
		}
		d.Append(state.SetAttribute(ctx, path.Root(rule.name), v)...)
	}
	for name, v := range map[string]attr.Value{"settings": settings, "checks_login": checksLogin, "github_login": githubLogin, "replay_login": replayLogin, "env": env, "env_for": envFor} {
		d.Append(state.SetAttribute(ctx, path.Root(name), v)...)
	}
}

func (r *previewSettingsResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	r.write(ctx, req.Config.GetAttribute, req.Plan.GetAttribute, &resp.State, &resp.Diagnostics)
}

func (r *previewSettingsResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	r.write(ctx, req.Config.GetAttribute, req.Plan.GetAttribute, &resp.State, &resp.Diagnostics)
}

func (r *previewSettingsResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var proj, settings, checksLogin, githubLogin, replayLogin types.String
	var env, envFor types.Map
	d := &resp.Diagnostics
	d.Append(req.State.GetAttribute(ctx, path.Root("project"), &proj)...)
	d.Append(req.State.GetAttribute(ctx, path.Root("settings"), &settings)...)
	d.Append(req.State.GetAttribute(ctx, path.Root("checks_login"), &checksLogin)...)
	d.Append(req.State.GetAttribute(ctx, path.Root("github_login"), &githubLogin)...)
	d.Append(req.State.GetAttribute(ctx, path.Root("replay_login"), &replayLogin)...)
	d.Append(req.State.GetAttribute(ctx, path.Root("env"), &env)...)
	d.Append(req.State.GetAttribute(ctx, path.Root("env_for"), &envFor)...)
	if d.HasError() {
		return
	}
	var got previewAnswer
	if err := r.c.call(ctx, http.MethodGet, previewsAt(proj.ValueString(), "settings"), nil, &got); notFound(err) {
		resp.State.RemoveResource(ctx)
		return
	} else if err != nil {
		d.AddError("reading the project's preview rules", err.Error())
		return
	}
	for _, rule := range previewRules {
		d.Append(resp.State.SetAttribute(ctx, path.Root(rule.name), jsonAttr(rule.kind, got.v[rule.name]))...)
	}
	checks, _ := got.v["checks"].(map[string]any)
	d.Append(resp.State.SetAttribute(ctx, path.Root("settings"), previewSettingsBack(settings, got.raw))...)
	d.Append(resp.State.SetAttribute(ctx, path.Root("checks_login"), readBackSealed(checksLogin, checks["login"], maskedLogin, nil))...)
	d.Append(resp.State.SetAttribute(ctx, path.Root("github_login"), readBackSealed(githubLogin, checks["login"], maskedLogin, nil))...)
	d.Append(resp.State.SetAttribute(ctx, path.Root("replay_login"), readBackSealed(replayLogin, got.v["replay_login"], maskedReplay, map[string]any{"method": "POST"}))...)
	d.Append(resp.State.SetAttribute(ctx, path.Root("env"), readBackVars(env, jsonAttr(kMap, got.v["env"])))...)
	d.Append(resp.State.SetAttribute(ctx, path.Root("env_for"), readBackVars(envFor, jsonAttr(kMapMap, got.v["env_for"])))...)
}

// Delete turns the project's previews off; its other rules stay for the next time.
func (r *previewSettingsResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var proj types.String
	resp.Diagnostics.Append(req.State.GetAttribute(ctx, path.Root("project"), &proj)...)
	if err := r.c.call(ctx, http.MethodPut, previewsAt(proj.ValueString(), "settings"), map[string]any{"enabled": false}, nil); err != nil && !notFound(err) {
		resp.Diagnostics.AddError("turning the project's previews off", err.Error())
	}
}

func (r *previewSettingsResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importProject(ctx, r.c, req, resp, "prj_…", false)
}

// ── roll_preview_bypass ──

type previewBypassModel struct {
	ID        types.String `tfsdk:"id"`
	Project   types.String `tfsdk:"project"`
	Rotation  types.Int64  `tfsdk:"rotation"`
	Secret    types.String `tfsdk:"secret"`
	Header    types.String `tfsdk:"header"`
	CreatedAt types.Int64  `tfsdk:"created_at"`
	MadeBy    types.String `tfsdk:"made_by"`
}

type previewBypass struct {
	Enabled   bool    `json:"enabled"`
	CreatedAt *int64  `json:"created_at"`
	MadeBy    *string `json:"made_by"`
	Header    string  `json:"header"`
	Secret    string  `json:"secret"`
}

type previewBypassResource struct{ c *client }

func newPreviewBypassResource() resource.Resource { return &previewBypassResource{} }

func (r *previewBypassResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_preview_bypass"
}

func (r *previewBypassResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	keep := []planmodifier.String{stringplanmodifier.UseStateForUnknown()}
	resp.Schema = schema.Schema{
		Description: "A project's bypass secret for CI (docs/previews.md, \"Access\"): a request with it in the header reaches any of the project's previews, so end-to-end tests run against them. One a project: making one stops the one before. It's its maker's (the token's person): it opens previews only while they still may. Destroying it revokes it. Imported by prj_…, without its secret.",
		Attributes: map[string]schema.Attribute{
			"id":       schema.StringAttribute{Computed: true, Description: "The project's id.", PlanModifiers: keep},
			"project":  schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace(), stringplanmodifier.UseStateForUnknown()}, Description: "prj_…; the provider's project when left out."},
			"rotation": schema.Int64Attribute{Optional: true, PlanModifiers: []planmodifier.Int64{int64planmodifier.RequiresReplace()}, Description: "Change it to rotate the secret: the resource is replaced, and the old secret stops working at once."},
			"secret": schema.StringAttribute{Computed: true, Sensitive: true, PlanModifiers: keep,
				Description: "The secret, for CI's x-roll-preview-bypass header. roll shows it once, when it's made, so it's kept in the state (sensitive) from that answer and never read back."},
			"header":     schema.StringAttribute{Computed: true, PlanModifiers: keep, Description: "The header it goes in."},
			"created_at": schema.Int64Attribute{Computed: true, PlanModifiers: []planmodifier.Int64{int64planmodifier.UseStateForUnknown()}, Description: "When it was made (Unix ms). One made since, elsewhere, is another secret: the resource is made again."},
			"made_by":    schema.StringAttribute{Computed: true, PlanModifiers: keep, Description: "Its maker's handle (\"operator\" for the operator's)."},
		},
	}
}

func (r *previewBypassResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	r.c = configure(req)
}

func (m *previewBypassModel) fill(b *previewBypass) {
	m.ID = m.Project
	m.Header = types.StringValue(b.Header)
	m.CreatedAt = types.Int64PointerValue(b.CreatedAt)
	m.MadeBy = types.StringPointerValue(b.MadeBy)
}

func (r *previewBypassResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m previewBypassModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	p, ok := project(r.c, m.Project)
	if !ok {
		resp.Diagnostics.AddError("which project?", "set project here or on the provider (ROLL_PROJECT)")
	}
	if resp.Diagnostics.HasError() {
		return
	}
	var b previewBypass
	if err := r.c.call(ctx, http.MethodPost, previewsAt(p, "bypass"), nil, &b); err != nil {
		resp.Diagnostics.AddError("making the bypass secret", err.Error())
		return
	}
	if b.Secret == "" {
		resp.Diagnostics.AddError("making the bypass secret", "roll's answer had no secret in it")
		return
	}
	m.Project = types.StringValue(p)
	m.fill(&b)
	m.Secret = types.StringValue(b.Secret)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

// current is the project's bypass when it's still the one in the state (an import takes it as
// it is).
func (r *previewBypassResource) current(ctx context.Context, m *previewBypassModel) (*previewBypass, error) {
	var b previewBypass
	if err := r.c.call(ctx, http.MethodGet, previewsAt(m.Project.ValueString(), "bypass"), nil, &b); err != nil {
		if notFound(err) {
			return nil, nil
		}
		return nil, err
	}
	if !b.Enabled || b.CreatedAt == nil || !m.CreatedAt.IsNull() && m.CreatedAt.ValueInt64() != *b.CreatedAt {
		return nil, nil
	}
	return &b, nil
}

// Read: gone, or rotated elsewhere (the state's secret no longer works), and it's made again.
func (r *previewBypassResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m previewBypassModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	b, err := r.current(ctx, &m)
	if err != nil {
		resp.Diagnostics.AddError("reading the bypass secret", err.Error())
		return
	}
	if b == nil {
		resp.State.RemoveResource(ctx)
		return
	}
	m.fill(b)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

// Update: nothing changes in place (rotation replaces it).
func (r *previewBypassResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m previewBypassModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

// Delete revokes it, unless the project's secret is another one by now (made elsewhere, or by
// create_before_destroy's replacement): that one isn't this resource's.
func (r *previewBypassResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m previewBypassModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	b, err := r.current(ctx, &m)
	if err == nil && b != nil {
		err = r.c.call(ctx, http.MethodDelete, previewsAt(m.Project.ValueString(), "bypass"), nil, nil)
	}
	if err != nil && !notFound(err) {
		resp.Diagnostics.AddError("revoking the bypass secret", err.Error())
	}
}

func (r *previewBypassResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importProject(ctx, r.c, req, resp, "prj_…", false)
}

// ── roll_preview_deploy_hook ──

type previewHookModel struct {
	ID       types.String `tfsdk:"id"`
	Project  types.String `tfsdk:"project"`
	Name     types.String `tfsdk:"name"`
	Branches types.List   `tfsdk:"branches"`
	Rotation types.Int64  `tfsdk:"rotation"`
	URL      types.String `tfsdk:"url"`
}

type previewHook struct {
	ID       string   `json:"id"`
	Name     string   `json:"name"`
	Branches []string `json:"branches"`
}

type previewHookResource struct{ c *client }

func newPreviewHookResource() resource.Resource { return &previewHookResource{} }

func (r *previewHookResource) Metadata(_ context.Context, req resource.MetadataRequest, resp *resource.MetadataResponse) {
	resp.TypeName = req.ProviderTypeName + "_preview_deploy_hook"
}

func (r *previewHookResource) Schema(_ context.Context, _ resource.SchemaRequest, resp *resource.SchemaResponse) {
	replace := []planmodifier.String{stringplanmodifier.RequiresReplace()}
	resp.Schema = schema.Schema{
		Description: "A project's deploy hook (docs/previews.md, \"Deploy hooks\"): a secret URL a headless CMS's publish webhook POSTs to, which builds the matching branches' previews again at their heads. At most 20 a project. It's its maker's, as the bypass secret is. Imported by prj_…/hk_…, without its URL.",
		Attributes: map[string]schema.Attribute{
			"id":      schema.StringAttribute{Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()}, Description: "hk_…"},
			"project": schema.StringAttribute{Optional: true, Computed: true, PlanModifiers: []planmodifier.String{stringplanmodifier.RequiresReplace(), stringplanmodifier.UseStateForUnknown()}, Description: "prj_…; the provider's project when left out."},
			"name":    schema.StringAttribute{Required: true, PlanModifiers: replace, Validators: []validator.String{stringvalidator.LengthBetween(1, 64)}, Description: "What calls it (1–64 characters)."},
			"branches": schema.ListAttribute{Optional: true, Computed: true, ElementType: types.StringType, PlanModifiers: []planmodifier.List{listplanmodifier.RequiresReplace()},
				Default: listdefault.StaticValue(types.ListValueMust(types.StringType, []attr.Value{types.StringValue("*")})), Description: "Globs on the branches whose previews it rebuilds ([\"*\"])."},
			"rotation": schema.Int64Attribute{Optional: true, PlanModifiers: []planmodifier.Int64{int64planmodifier.RequiresReplace()}, Description: "Change it for a new URL: the hook is replaced, and the old URL stops working."},
			"url": schema.StringAttribute{Computed: true, Sensitive: true, PlanModifiers: []planmodifier.String{stringplanmodifier.UseStateForUnknown()},
				Description: "The hook: the URL is the credential. roll shows it once, when it's made, so it's kept in the state (sensitive) from that answer and never read back."},
		},
	}
}

func (r *previewHookResource) Configure(_ context.Context, req resource.ConfigureRequest, _ *resource.ConfigureResponse) {
	r.c = configure(req)
}

func (r *previewHookResource) Create(ctx context.Context, req resource.CreateRequest, resp *resource.CreateResponse) {
	var m previewHookModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	p, ok := project(r.c, m.Project)
	if !ok {
		resp.Diagnostics.AddError("which project?", "set project here or on the provider (ROLL_PROJECT)")
	}
	branches := list2strings(ctx, m.Branches, &resp.Diagnostics)
	if resp.Diagnostics.HasError() {
		return
	}
	var made struct {
		Hook previewHook `json:"hook"`
		Path string      `json:"path"`
	}
	if err := r.c.call(ctx, http.MethodPost, previewsAt(p, "hooks"), map[string]any{"name": m.Name.ValueString(), "branches": branches}, &made); err != nil {
		resp.Diagnostics.AddError("making the deploy hook", err.Error())
		return
	}
	if made.Hook.ID == "" || !strings.HasPrefix(made.Path, "/v1/previews/hooks/") {
		resp.Diagnostics.AddError("making the deploy hook", "roll's answer had no hook in it")
		return
	}
	m.Project, m.ID, m.URL = types.StringValue(p), types.StringValue(made.Hook.ID), types.StringValue(r.c.api+made.Path)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

// Read: whether the project still has it (a leaked one is revoked by roll, one whose maker may
// no longer open the project's previews is deleted). Its URL is the state's.
func (r *previewHookResource) Read(ctx context.Context, req resource.ReadRequest, resp *resource.ReadResponse) {
	var m previewHookModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	var list struct {
		Hooks []previewHook `json:"hooks"`
	}
	if err := r.c.call(ctx, http.MethodGet, previewsAt(m.Project.ValueString(), "hooks"), nil, &list); notFound(err) {
		resp.State.RemoveResource(ctx)
		return
	} else if err != nil {
		resp.Diagnostics.AddError("reading the deploy hook", err.Error())
		return
	}
	for _, h := range list.Hooks {
		if h.ID != m.ID.ValueString() {
			continue
		}
		m.Name = types.StringValue(h.Name)
		branches, d := types.ListValueFrom(ctx, types.StringType, h.Branches)
		resp.Diagnostics.Append(d...)
		m.Branches = branches
		resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
		return
	}
	resp.State.RemoveResource(ctx)
}

// Update: nothing changes in place (every attribute replaces it).
func (r *previewHookResource) Update(ctx context.Context, req resource.UpdateRequest, resp *resource.UpdateResponse) {
	var m previewHookModel
	resp.Diagnostics.Append(req.Plan.Get(ctx, &m)...)
	resp.Diagnostics.Append(resp.State.Set(ctx, m)...)
}

func (r *previewHookResource) Delete(ctx context.Context, req resource.DeleteRequest, resp *resource.DeleteResponse) {
	var m previewHookModel
	resp.Diagnostics.Append(req.State.Get(ctx, &m)...)
	if resp.Diagnostics.HasError() {
		return
	}
	if err := r.c.call(ctx, http.MethodDelete, previewsAt(m.Project.ValueString(), "hooks/"+url.PathEscape(m.ID.ValueString())), nil, nil); err != nil && !notFound(err) {
		resp.Diagnostics.AddError("deleting the deploy hook", err.Error())
	}
}

// ImportState takes `prj_…/hk_…` (or `hk_…` in the provider's project), without its URL.
func (r *previewHookResource) ImportState(ctx context.Context, req resource.ImportStateRequest, resp *resource.ImportStateResponse) {
	importProject(ctx, r.c, req, resp, "prj_…/hk_…", true)
}
