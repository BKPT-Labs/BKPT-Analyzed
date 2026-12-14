#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Read-only discovery evaluation, never hardware acceptance.

Build `cargo build -p bkpt-debug-runtime --example agent_discovery`, save the
current Toolkit `capabilities` JSON outside the repository, then pass --driver,
--manifest and --output (also outside the repository). The 50 frozen requests
exercise selection, not execution. No external packages are needed for retrieval.
Optional --model uses DeepSeek's chat API, DEEPSEEK_API_KEY and jsonschema to
measure a bounded tool loop over the same native discovery functions. Results
include actual token usage, calls and elapsed time, not estimated token savings.
"""
import argparse
import concurrent.futures
import json
import os
from pathlib import Path
import statistics
import subprocess
import time
import urllib.error
import urllib.request


def compact(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False)


class Directory:
    def __init__(self, driver, manifest):
        self.process = subprocess.Popen(
            [str(driver), str(manifest)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True, encoding="utf-8",
            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        )

    def call(self, **request):
        self.process.stdin.write(compact(request) + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError("Native discovery driver exited: " + self.process.stderr.read()[:1000])
        return json.loads(line)

    def close(self):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.process.stdout.close()
        self.process.stderr.close()

    def all(self, **filters):
        result = self.call(action="catalog", **filters)["result"]
        while result["next_offset"] is not None:
            page = self.call(action="catalog", offset=result["next_offset"], **filters)["result"]
            result["operations"].extend(page["operations"])
            result["next_offset"] = page["next_offset"]
        return result


def covered(case, names):
    """Candidate coverage, not a correctness claim about arbitrary extra steps."""
    return any(set(sequence).issubset(names) for sequence in case["alternatives"])


def retrieval(args, cases):
    directory = Directory(args.driver, args.manifest)
    try:
        full = directory.all()
        baseline = directory.call(action="baseline")["result"]
        all_names = {row["name"] for row in full["operations"]}
        manifest_names = {row["name"] for row in json.loads(args.manifest.read_text(encoding="utf-8-sig"))["operations"]}
        # Enumerate pages and every category, so categories cannot hide a command.
        paged, offset = set(), 0
        while True:
            page = directory.call(action="catalog", offset=offset, limit=7)["result"]
            paged.update(row["name"] for row in page["operations"])
            if page["next_offset"] is None:
                break
            offset = page["next_offset"]
        families = set()
        for category in full["categories"]:
            page = directory.all(category=category)
            families.update(row["name"] for row in page["operations"])
        assert manifest_names == all_names == paged == families
        for name in all_names:
            exact = directory.call(action="discover", query=name)["result"]
            assert exact["operations"][0]["name"] == name
            assert directory.call(action="describe", operation=name)["ok"]
        assert not directory.call(action="execute", operation="run.continue")["ok"]
        rows = []
        for case in cases:
            assert all(set(sequence) <= all_names for sequence in case["alternatives"]), case["id"]
            start = time.perf_counter()
            result = directory.call(action="discover", query=case["request"], limit=5)["result"]
            names = [row["name"] for row in result["operations"]]
            rows.append({"id": case["id"], "top5": names, "covered": covered(case, names),
                         "response_bytes": len(compact(result).encode()),
                         "elapsed_ms": (time.perf_counter() - start) * 1000})
        baseline_names = {row["name"] for row in baseline["operations"]}
        return {"scope": "Deterministic catalog enumeration and literal-request keyword retrieval; no model or hardware",
                "operations": len(all_names), "categories": full["categories"],
                "identity": full["toolkit_identity"], "contract_revision": full["contract_revision"],
                "requests": len(cases), "positive_requests": sum(bool(c["alternatives"]) for c in cases),
                "catalog_gap_requests": sum(bool(c.get("expected_unavailable")) for c in cases),
                "baseline_candidate_coverage": sum(covered(c, baseline_names) for c in cases),
                "fixture_sanity_requests_covered_by_directory": sum(covered(c, all_names) for c in cases),
                "search_top5_coverage": sum(row["covered"] for row in rows),
                "full_catalog_bytes": len(compact(full).encode()),
                "median_search_bytes": statistics.median(row["response_bytes"] for row in rows),
                "median_search_ms": statistics.median(row["elapsed_ms"] for row in rows), "rows": rows}
    finally:
        directory.close()


TOOLS = [
    {"type": "function", "function": {"name": "bkpt_debug", "description": "Read-only directory lookup. No execution or hardware access.",
        "parameters": {"type": "object", "properties": {
            "action": {"enum": ["catalog", "discover", "describe"]},
            "operation": {"type": "string"}, "category": {"type": "string"}, "query": {"type": "string"},
            "offset": {"type": "integer"}, "limit": {"type": "integer"}}, "required": ["action"]}}},
    {"type": "function", "function": {"name": "finish", "description": "Submit the capability recommendation. This cannot execute anything.",
        "parameters": {"type": "object", "properties": {
            "operations": {"type": "array", "maxItems": 4, "items": {"type": "object", "properties": {
                "name": {"type": "string"}, "host_access": {"enum": ["execute", "not_exposed", "incompatible_effect"]},
                "arguments": {"type": "object"}}, "required": ["name", "host_access"]}},
            "explanation": {"type": "string"}}, "required": ["operations", "explanation"]}}},
]


def model_case(args, case, mode):
    import jsonschema  # Optional dependency; no homemade JSON Schema validator.
    directory = Directory(args.driver, args.manifest)
    started = time.perf_counter()
    trace, usage, described = [], {"prompt_tokens": 0, "completion_tokens": 0, "prompt_cache_hit_tokens": 0}, set()
    answer, error = None, None
    rounds = 0
    try:
        full = directory.all()
        all_rows = {row["name"]: row for row in full["operations"]}
        baseline = directory.call(action="baseline")["result"]
        baseline_names = {row["name"] for row in baseline["operations"]}
        initial = baseline if mode == "baseline" else full if mode == "full" else {
            "categories": full["categories"], "total_operations": full["total_operations"],
            "instruction": "Browse categories or search, then describe. A search miss is not proof of absence; fall back to catalog."}
        system = (
            "Recommend the smallest relevant Toolkit operation sequence for the user's request. This is a discovery test, "
            "not a live debugging session: do not execute, attach, request control, invent observations or generate GDB scripts. "
            "A capability may be relevant even when this host cannot execute it. Report host_access exactly. "
            "Use finish with at most four operations, or [] if no available directory entry fits. Describe selected operations "
            "before finishing. For a request specifying concrete arguments, include them according to describe's argument "
            "schema AND host_constraints; omit arguments for general capability questions or when required facts are missing. "
            "You have at most 8 API rounds. Catalog metadata follows: " + compact(initial)
        )
        if mode == "baseline":
            system += " Only the supplied 11-operation catalog is available in this comparison."
        if mode == "category":
            system += " This comparison supports category browsing and describe, but no keyword discover."
        messages = [{"role": "system", "content": system}, {"role": "user", "content": case["request"]}]
        for rounds in range(1, 9):
            body = {"model": args.model, "messages": messages, "tools": TOOLS, "temperature": 0,
                    "max_tokens": 1800, "thinking": {"type": "disabled"}}
            request = urllib.request.Request("https://api.deepseek.com/v1/chat/completions",
                data=compact(body).encode(), headers={"Authorization": "Bearer " + os.environ["DEEPSEEK_API_KEY"], "Content-Type": "application/json"})
            # No automatic retry: preserve provider failures in the denominator and usage evidence.
            with urllib.request.urlopen(request, timeout=90) as response:
                result = json.load(response)
            for key in usage:
                usage[key] += result.get("usage", {}).get(key, 0)
            message = result["choices"][0]["message"]
            calls = message.get("tool_calls", [])
            messages.append({key: message[key] for key in ("role", "content", "tool_calls", "reasoning_content") if key in message})
            if not calls:
                messages.append({"role": "user", "content": "Submit the recommendation with finish, using only directory entries."})
                continue
            for call in calls:
                params = json.loads(call["function"]["arguments"])
                if call["function"]["name"] == "finish":
                    answer = params
                    break
                if call["function"]["name"] != "bkpt_debug":
                    output = {"ok": False, "error": "Unknown tool"}
                elif params.get("action") not in ("catalog", "discover", "describe"):
                    output = {"ok": False, "error": "Discovery only"}
                elif mode == "baseline" and params.get("action") != "describe":
                    output = {"ok": True, "result": baseline}
                elif mode == "baseline" and params.get("operation") not in baseline_names:
                    output = {"ok": False, "error": "Not in this comparison's directory"}
                elif mode == "category" and params.get("action") == "discover":
                    output = {"ok": False, "error": "Use catalog with a category in this comparison"}
                else:
                    output = directory.call(**params)
                    if params.get("action") == "describe" and output["ok"]:
                        described.add(params["operation"])
                trace.append({"request": params, "ok": output["ok"], "response_bytes": len(compact(output).encode())})
                messages.append({"role": "tool", "tool_call_id": call["id"], "content": compact(output)})
            if answer is not None:
                break
        selected = answer.get("operations", []) if answer else []
        names = [row["name"] for row in selected]
        valid_access = all(row["name"] in all_rows and row.get("host_access") == all_rows[row["name"]]["availability"]["host_access"] for row in selected)
        argument_checks = []
        for name, expected in case.get("arguments", {}).items():
            row = next((row for row in selected if row["name"] == name), {})
            arguments = row.get("arguments")
            valid = isinstance(arguments, dict) and all(arguments.get(key) == value for key, value in expected.items())
            if valid:
                descriptor = directory.call(action="describe", operation=name)["result"]
                try:
                    jsonschema.Draft202012Validator(descriptor["arguments"]).validate(arguments)
                except jsonschema.ValidationError:
                    valid = False
            argument_checks.append({"operation": name, "valid_schema_and_expected_values": bool(valid)})
        return {"id": case["id"], "mode": mode, "model": args.model, "answer": answer,
                "selected_required_operations": covered(case, names) if case["alternatives"] else None,
                "recognized_catalog_gap": (answer is not None and not names) if case.get("expected_unavailable") else None,
                "valid_host_access": valid_access,
                "described_required_operations": covered(case, described) if case["alternatives"] else None,
                "described_selected": bool(names) and set(names) <= described,
                "arguments": argument_checks, "rounds": rounds, "tool_calls": len(trace), "trace": trace,
                "usage": usage, "elapsed_seconds": time.perf_counter() - started, "error": error}
    except (Exception,) as failure:
        # Do not include request headers or credentials in diagnostics.
        return {"id": case["id"], "mode": mode, "model": args.model, "error": type(failure).__name__ + ": " + str(failure)[:400],
                "rounds": rounds, "usage": usage, "elapsed_seconds": time.perf_counter() - started}
    finally:
        directory.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--driver", type=Path, required=True)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--cases", type=Path, default=Path(__file__).resolve().parents[1] / "crates/bkpt_debug_runtime/tests/agent_discovery_requests.json")
    parser.add_argument("--model", help="Optional DeepSeek model; requires DEEPSEEK_API_KEY and jsonschema")
    parser.add_argument("--modes", nargs="+", choices=["baseline", "full", "category", "search"], default=["baseline", "full", "category", "search"])
    parser.add_argument("--case-limit", type=int)
    parser.add_argument("--jobs", type=int, choices=range(1, 9), default=4)
    args = parser.parse_args()
    repository = Path(__file__).resolve().parents[1]
    if args.output.resolve().is_relative_to(repository):
        parser.error("Write generated evidence outside the repository")
    cases = json.loads(args.cases.read_text(encoding="utf-8"))["cases"]
    report = retrieval(args, cases)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(compact({key: value for key, value in report.items() if key != "rows"}), flush=True)
    if args.model:
        if not os.environ.get("DEEPSEEK_API_KEY"):
            parser.error("DEEPSEEK_API_KEY is required for model evaluation")
        import jsonschema
        model_path = args.output.with_suffix(".model.jsonl")
        with model_path.open("w", encoding="utf-8") as output, concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
            futures = [pool.submit(model_case, args, case, mode) for case in cases[:args.case_limit] for mode in args.modes]
            for future in concurrent.futures.as_completed(futures):
                row = future.result()
                output.write(compact(row) + "\n")
                output.flush()
                print(compact({key: row.get(key) for key in ("id", "mode", "selected_required_operations", "rounds", "error")}), flush=True)


if __name__ == "__main__":
    main()
