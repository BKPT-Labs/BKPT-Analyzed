#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later

"""Exercise the Build toolbar and create a fresh ELF in a disposable Studio project."""

import argparse
import importlib.util
import time
from pathlib import Path


def verify(client, project, configuration, preset, target, agent=False):
    def status():
        return client.call("build-status")

    def wait(check, description):
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            state = status()
            if not state["busy"] and not state["checking"]:
                if state["error"]:
                    raise RuntimeError(state["error"])
                if check(state):
                    return state
            time.sleep(.2)
        raise RuntimeError(f"Timed out waiting for {description}: {state['message']}")

    def click(selector):
        client.call("ui-click", selector=selector)

    state = wait(lambda value: value["loaded"], "project settings")
    if Path(state["root"]).resolve() != project or not state["draft"]:
        raise ValueError("Open the populated disposable project before running this check")
    if state["configuration"] != configuration or state["dirty"]:
        raise ValueError("Select the expected saved configuration before running this check")
    config = next(item for item in state["draft"]["configurations"] if item["id"] == configuration)
    if agent:
        if config["images"] or len(config["units"]) != 1:
            raise ValueError("Use an unmapped single-firmware fixture to exercise automatic target discovery")
        unit_id = config["units"][0]["id"]
    else:
        unit_id = next(item["unit"] for item in config["images"] if item["artifact"] == target)
    output = Path(state["local"]["buildDirectories"][configuration][unit_id]).resolve()
    if output.exists() and any(output.iterdir()):
        raise ValueError("Use a fresh build folder so a stale ELF cannot pass this check")

    if agent:
        def operation(name, directory):
            return client.call("setup-agent-operation", root=str(project), configuration=configuration,
                               operation=name, directories={unit_id: str(directory)})
        try:
            operation("configure", output.with_name(output.name + "-unapproved"))
        except RuntimeError as error:
            if "differ" not in str(error):
                raise
        else:
            raise AssertionError("Studio accepted a different output directory")
        checked = operation("configure", output)
        if not any(item["field"] == "verify" and item["complete"] for item in checked["requirements"]):
            raise AssertionError("Studio did not verify the compiler")
        built = operation("build", output)
        if built["dirty"] or not built["artifacts"][unit_id][target]["fingerprint"]:
            raise AssertionError("Studio did not save the discovered mapping and verify the firmware")
    else:
        click("transport-build")
        click("quick-build-settings")
        state = wait(lambda value: value["stage"] == "build" and value["recipes"], "CMake preset discovery")
        if not any("configure preset" in field["label"] and field["value"] == preset for field in state["fields"]):
            raise AssertionError(f"The Build view did not load configure preset {preset}")
        client.call("ui-bounds", selector="refresh-cmake-presets")

        click("transport-build")
        click("quick-build-configure")
        wait(lambda value: value["units"] and not value["stale"] and
             any(item["field"] == "verify" and item["complete"] for item in value["requirements"]),
             "Studio's compiler and toolchain check")
        click("transport-build")
        click("quick-build-build")

    def fresh_elf(value):
        for unit in value["units"] or []:
            if unit["id"] != unit_id:
                continue
            for artifact in unit["artifacts"]:
                path = Path(artifact["path"]).resolve()
                if artifact["target"] == target and path.is_file() and any(output.samefile(parent) for parent in path.parents):
                    with path.open("rb") as stream:
                        if stream.read(4) == b"\x7fELF":
                            return path
        return None

    state = wait(fresh_elf, "firmware ELF")
    remaining = [item["label"] for item in state["requirements"] if not item["complete"]]
    if not state["requirements"] or remaining:
        raise AssertionError(f"Studio setup is incomplete after the build: {remaining}")
    terminal = client.call("build-terminal")
    if not any(target in line for line in terminal["text"]):
        raise AssertionError("The build terminal did not report the selected firmware target")
    return fresh_elf(state)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--automation-dir", type=Path, required=True)
    parser.add_argument("--project", type=Path, required=True)
    parser.add_argument("--configuration", required=True)
    parser.add_argument("--preset", required=True)
    parser.add_argument("--target", required=True)
    parser.add_argument("--agent", action="store_true", help="Run the agent's Studio operations on an unmapped fixture")
    args = parser.parse_args()
    spec = importlib.util.spec_from_file_location("bkpt_benchmark", Path(__file__).with_name("benchmark-bkpt.py"))
    hooks = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(hooks)
    artifact = verify(hooks.Automation(args.automation_dir), args.project.resolve(),
                      args.configuration, args.preset, args.target, args.agent)
    print(f"Built {artifact} through the Studio Build view")


if __name__ == "__main__":
    main()
