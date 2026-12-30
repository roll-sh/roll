#!/usr/bin/env python3
"""What CloudFormation would make of one template and not of another, with the same parameters.

    compare.py live.yaml trial.yaml [Parameter=value ...]

Parameters that aren't given have their defaults, so give those of the stack that matter (docs/databases/mysql-on.md). It reads two
files and asks nobody. Needs PyYAML.
"""
import json, sys, yaml


class Loader(yaml.SafeLoader):
    pass


def tagged(loader, tag, node):
    read = {yaml.ScalarNode: loader.construct_scalar, yaml.SequenceNode: lambda n: loader.construct_sequence(n, True), yaml.MappingNode: lambda n: loader.construct_mapping(n, True)}
    return {tag if tag in ("Ref", "Condition") else f"Fn::{tag}": read[type(node)](node)}


Loader.add_multi_constructor("!", tagged)
NOTHING = object()


def made(path, given):
    """The template's resources, its conditions decided."""
    with open(path) as f:
        t = yaml.load(f, Loader)
    has = {k: v.get("Default") for k, v in t["Parameters"].items()}
    has.update((k, v) for k, v in given.items() if k in has)
    conditions = t.get("Conditions", {})

    def holds(c):
        if isinstance(c, str):
            return holds(conditions[c])
        (kind, of), = c.items()
        if kind == "Fn::Equals":
            a, b = (str(has[x["Ref"]]) if isinstance(x, dict) else str(x) for x in of)
            return a == b
        return {"Condition": holds, "Fn::Not": lambda l: not holds(l[0]), "Fn::And": lambda l: all(map(holds, l)), "Fn::Or": lambda l: any(map(holds, l))}[kind](of)

    def value(x):
        if isinstance(x, list):
            return [v for v in map(value, x) if v is not NOTHING]
        if not isinstance(x, dict):
            return x
        if set(x) == {"Fn::If"}:
            condition, yes, no = x["Fn::If"]
            return value(yes if holds(condition) else no)
        if x == {"Ref": "AWS::NoValue"}:
            return NOTHING
        if set(x) == {"Ref"} and x["Ref"] in has:
            return has[x["Ref"]]
        out = {k: v for k, v in ((k, value(v)) for k, v in x.items()) if v is not NOTHING}
        if set(out) == {"Fn::Join"} and all(isinstance(p, str) for p in out["Fn::Join"][1]):
            return out["Fn::Join"][0].join(out["Fn::Join"][1])
        return out

    return {k: value(v) for k, v in t["Resources"].items() if "Condition" not in v or holds(v["Condition"])}


def show(sign, at, x):
    print(sign, at, json.dumps(x))


def differ(a, b, at=""):
    """Prints what differs, and says how much."""
    if a == b:
        return 0
    if isinstance(a, dict) and isinstance(b, dict):
        return sum(differ(a.get(k, NOTHING), b.get(k, NOTHING), f"{at}.{k}".lstrip(".")) for k in sorted({*a, *b}))
    if isinstance(a, list) and isinstance(b, list):
        if all(isinstance(x, dict) and "Name" in x for x in a + b):
            return differ({x["Name"]: x for x in a}, {x["Name"]: x for x in b}, at)
        gone, new = [x for x in a if x not in b], [x for x in b if x not in a]
        [show("-", at, x) for x in gone], [show("+", at, x) for x in new]
        return len(gone) + len(new)
    if a is not NOTHING:
        show("-", at, a)
    if b is not NOTHING:
        show("+", at, b)
    return 1


if __name__ == "__main__":
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    given = dict(p.split("=", 1) for p in sys.argv[3:])
    n = differ(made(sys.argv[1], given), made(sys.argv[2], given))
    print(f"{n} differences" if n else "nothing differs")
