"""Print a suite's numbered inputs followed by its saved trap requests for --no-traps."""

import json
import sys
import tomllib
from pathlib import Path

inputs = Path(sys.argv[1])
suite = inputs.parent
root = suite.parent.parent if suite.name == "recording" else suite
cases = root / "rust/app-cases"
manifest = json.loads((cases / "rust-anything.json").read_text())
sys.stdout.write(inputs.read_text())
for name in manifest["recorded"]:
    if name.startswith("trap-"):
        case = tomllib.loads((cases / "http" / f"{name}.toml").read_text())
        print(json.dumps({"name": name, **case["request"]}))
