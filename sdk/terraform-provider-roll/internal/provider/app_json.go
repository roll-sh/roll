package provider

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"math/big"
	"sort"
	"strings"

	"github.com/hashicorp/terraform-plugin-framework/diag"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/resource/schema/planmodifier"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// roll apps' settings that go to the API as JSON (`jsonencode({...})`): a service's `run` and
// `build`, an environment's `settings`. The state keeps the configuration's own text, compared by
// meaning, and only the keys the configuration names are roll's to answer for.

// jsonValue is `text` decoded, its numbers kept as written.
func jsonValue(text string) (any, error) {
	dec := json.NewDecoder(strings.NewReader(text))
	dec.UseNumber()
	var v any
	if err := dec.Decode(&v); err != nil {
		return nil, err
	}
	if dec.More() {
		return nil, fmt.Errorf("more than one JSON value")
	}
	return v, nil
}

// jsonObject is a JSON attribute's object: none when it's unset or not known yet.
func jsonObject(v types.String) (map[string]any, error) {
	if v.IsNull() || v.IsUnknown() {
		return nil, nil
	}
	x, err := jsonValue(v.ValueString())
	if err != nil {
		return nil, err
	}
	o, ok := x.(map[string]any)
	if !ok {
		return nil, fmt.Errorf("not a JSON object")
	}
	return o, nil
}

// checkJSONObject is ValidateConfig for a JSON attribute: an object, with none of `owned` (keys
// that have an attribute of their own, by the attribute's name).
func checkJSONObject(d *diag.Diagnostics, name string, v types.String, owned map[string]string) map[string]any {
	o, err := jsonObject(v)
	if err != nil {
		d.AddAttributeError(path.Root(name), name, "a JSON object (jsonencode({...})): "+err.Error())
		return nil
	}
	keys := make([]string, 0, len(o))
	for k := range o {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	for _, k := range keys {
		if attr, ok := owned[k]; ok {
			d.AddAttributeError(path.Root(name), name, fmt.Sprintf("%s has an attribute of its own: set %s", k, attr))
		}
	}
	return o
}

func sameNumber(a, b json.Number) bool {
	x, okX := new(big.Float).SetString(a.String())
	y, okY := new(big.Float).SetString(b.String())
	return okX && okY && x.Cmp(y) == 0
}

// sameJSON: two values that mean the same (key order and spacing aside, 1 and 1.0 alike).
func sameJSON(a, b any) bool {
	switch x := a.(type) {
	case map[string]any:
		y, ok := b.(map[string]any)
		if !ok || len(x) != len(y) {
			return false
		}
		for k, v := range x {
			w, ok := y[k]
			if !ok || !sameJSON(v, w) {
				return false
			}
		}
		return true
	case []any:
		y, ok := b.([]any)
		if !ok || len(x) != len(y) {
			return false
		}
		for i := range x {
			if !sameJSON(x[i], y[i]) {
				return false
			}
		}
		return true
	case json.Number:
		y, ok := b.(json.Number)
		return ok && sameNumber(x, y)
	}
	return a == b
}

// What the API leaves out of a service's `run` when it's a default that isn't "nothing"
// (crates/apps-control/src/model.rs: `skip_serializing_if` on a true, or on a named default), by
// its path in the answer.
var appRunDefaults = map[string]any{"public": true, "restart": "always", "rollout.overlap": true}

func under(at, key string) string {
	if at == "" {
		return key
	}
	return at + "." + key
}

// unsetJSON: is `v` what the API leaves out of an answer at `at`? Its default: the one
// `defaults` names for the path, else false, nothing, none.
func unsetJSON(v any, at string, defaults map[string]any) bool {
	if v == nil {
		return true
	}
	if d, ok := defaults[at]; ok {
		return sameJSON(v, d)
	}
	switch x := v.(type) {
	case bool:
		return !x
	case []any:
		return len(x) == 0
	case map[string]any:
		// An object the answer leaves out whole: every key of it at its default.
		for k, w := range x {
			if !unsetJSON(w, under(at, k), defaults) {
				return false
			}
		}
		return true
	}
	return false
}

// holdsJSON: does the API's `got` still say everything the configuration's `want` does? Keys
// only the API has are its defaults, at any depth; a null in the configuration asks for the
// default, whatever that is; a key the API leaves out is at its default (`defaults`, by path
// from `at`; a list's items share the list's path).
func holdsJSON(want, got any, at string, defaults map[string]any) bool {
	switch x := want.(type) {
	case nil:
		return true
	case map[string]any:
		y, ok := got.(map[string]any)
		if !ok {
			return false
		}
		for k, v := range x {
			if w, ok := y[k]; ok {
				if !holdsJSON(v, w, under(at, k), defaults) {
					return false
				}
			} else if !unsetJSON(v, under(at, k), defaults) {
				return false
			}
		}
		return true
	case []any:
		y, ok := got.([]any)
		if !ok || len(x) != len(y) {
			return false
		}
		for i := range x {
			if !holdsJSON(x[i], y[i], at, defaults) {
				return false
			}
		}
		return true
	}
	return sameJSON(want, got)
}

// shapedJSON is the API's `got` cut to what the configuration's `want` names, so a change made
// elsewhere shows as that change and nothing else. A key the API left out at a named default
// reads as that default.
func shapedJSON(want, got any, at string, defaults map[string]any) any {
	switch x := want.(type) {
	case nil:
		return nil
	case map[string]any:
		y, ok := got.(map[string]any)
		if !ok {
			return got
		}
		out := map[string]any{}
		for k, v := range x {
			if w, ok := y[k]; ok {
				out[k] = shapedJSON(v, w, under(at, k), defaults)
			} else if d, ok := defaults[under(at, k)]; ok && v != nil {
				out[k] = d
			} else if v == nil {
				out[k] = nil
			}
		}
		return out
	case []any:
		y, ok := got.([]any)
		if !ok {
			return got
		}
		out := make([]any, len(y))
		for i := range y {
			out[i] = y[i]
			if i < len(x) {
				out[i] = shapedJSON(x[i], y[i], at, defaults)
			}
		}
		return out
	}
	return got
}

// readBackJSON is a JSON attribute after a read: its own text while the API still says what it
// names, else the API's values for those keys. Unset stays unset: nothing is read into it.
// `defaults` are the values the API leaves out of this answer, by path.
func readBackJSON(had types.String, got json.RawMessage, defaults map[string]any) types.String {
	want, err := jsonObject(had)
	if err != nil || want == nil {
		return had
	}
	dec := json.NewDecoder(bytes.NewReader(got))
	dec.UseNumber()
	var have any
	if err := dec.Decode(&have); err != nil || holdsJSON(want, have, "", defaults) {
		return had
	}
	out, err := json.Marshal(shapedJSON(want, have, "", defaults))
	if err != nil {
		return had
	}
	return types.StringValue(string(out))
}

// patchJSON puts a JSON attribute's keys into `body`; on a change, a key the state's had and
// the plan's doesn't goes as null, the API's "back to the default".
func patchJSON(body map[string]any, plan, prior types.String) {
	now, _ := jsonObject(plan)
	before, _ := jsonObject(prior)
	for k := range before {
		if _, ok := now[k]; !ok {
			body[k] = nil
		}
	}
	for k, v := range now {
		body[k] = v
	}
}

// sameJSONText keeps the state's text when the configuration's means the same: reordered keys
// and other spacing plan no change.
type sameJSONText struct{}

func (sameJSONText) Description(context.Context) string {
	return "Compared by meaning: key order and spacing make no change."
}

func (m sameJSONText) MarkdownDescription(ctx context.Context) string { return m.Description(ctx) }

func (sameJSONText) PlanModifyString(_ context.Context, req planmodifier.StringRequest, resp *planmodifier.StringResponse) {
	if req.ConfigValue.IsNull() || req.ConfigValue.IsUnknown() || req.StateValue.IsNull() || req.StateValue.IsUnknown() {
		return
	}
	a, errA := jsonValue(req.ConfigValue.ValueString())
	b, errB := jsonValue(req.StateValue.ValueString())
	if errA == nil && errB == nil && sameJSON(a, b) {
		resp.PlanValue = req.StateValue
	}
}
