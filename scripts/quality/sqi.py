#!/usr/bin/env python3

import argparse
import json
from pathlib import Path
import tomllib


def score(data):
    areas = {}
    for area, definition in data["areas"].items():
        items = definition["items"]
        if sum(item["weight"] for item in items) != 100:
            raise ValueError(f"{area}: item weights must sum to 100")
        assessed = []
        for item in items:
            before, after = item["before"], item["after"]
            if (before is None) != (after is None):
                raise ValueError(f"{area}/{item['id']}: comparison coverage differs")
            if before is None:
                if item["before_evidence"] != "E0" or item["after_evidence"] != "E0":
                    raise ValueError(f"{area}/{item['id']}: unscored evidence must be E0")
                continue
            for value, evidence in [(before, item["before_evidence"]), (after, item["after_evidence"])]:
                if not isinstance(value, int) or not 0 <= value <= 5 or evidence not in ("E1", "E2", "E3"):
                    raise ValueError(f"{area}/{item['id']}: invalid rating or evidence")
            assessed.append(item)
        coverage = sum(item["weight"] for item in assessed)
        if not coverage:
            raise ValueError(f"{area}: no assessed items")
        before = sum(item["weight"] * item["before"] / 5 for item in assessed) * 100 / coverage
        after = sum(item["weight"] * item["after"] / 5 for item in assessed) * 100 / coverage
        areas[area] = {"before": before, "after": after, "delta_points": after - before, "coverage_percent": coverage,
                       "unverified": [item["id"] for item in items if item["before"] is None],
                       "expert_observation_items": [item["id"] for item in items if "E1" in (item["before_evidence"], item["after_evidence"]) ]}
    if sum(data["area_weights"].values()) != 1 or set(areas) != set(data["area_weights"]):
        raise ValueError("area weights must match the evaluated areas and sum to 1")
    before = sum(data["area_weights"][area] * value["before"] for area, value in areas.items())
    after = sum(data["area_weights"][area] * value["after"] for area, value in areas.items())
    return {"areas": areas, "SQI": {"before": before, "after": after, "delta_points": after - before,
            "coverage_percent": sum(data["area_weights"][area] * value["coverage_percent"] for area, value in areas.items()),
            "provisional": True}, "score_kind": "Fixed-rubric assessment; not a physical measurement or real-user outcome"}


def dependencies(root):
    paths = sorted((root / "crates").glob("*/Cargo.toml")) + [root / "bin/noa-code/Cargo.toml"]
    manifests = [tomllib.loads(path.read_text()) for path in paths]
    names = {manifest["package"]["name"] for manifest in manifests}
    graph = {manifest["package"]["name"]: sorted({value.get("package", key) if isinstance(value, dict) else key
             for key, value in manifest.get("dependencies", {}).items()} & names) for manifest in manifests}
    cycles = set()

    def depth(package, trail):
        if package in trail:
            loop = trail[trail.index(package):]
            cycles.add(min(tuple(loop[index:] + loop[:index]) for index in range(len(loop))))
            return 0
        return max([0] + [1 + depth(dependency, trail + [package]) for dependency in graph[package]])

    maximum = max(depth(package, []) for package in graph)
    return {"scope": "Declared normal workspace dependencies only; not all features/targets or external dependency security",
            "packages": len(graph), "edges": sum(map(len, graph.values())), "cycles": sorted(map(list, cycles)),
            "maximum_depth": maximum if not cycles else None, "graph": graph}


def main():
    parser = argparse.ArgumentParser(description="Recalculate frozen SQI ratings and the declared workspace graph.")
    parser.add_argument("--scores", type=Path, default=Path("docs/quality/sqi-scores.json"))
    parser.add_argument("--root", type=Path, default=Path("."))
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    result = score(json.loads(args.scores.read_text()))
    result["dependencies"] = dependencies(args.root)
    encoded = json.dumps(result, ensure_ascii=False, indent=2) + "\n"
    if args.output:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(encoded)
    print(encoded, end="")


if __name__ == "__main__":
    main()
