#!/usr/bin/env python3
"""Exit the provider CLI while an owned descendant retains its output descriptors."""
import json
from pathlib import Path
import subprocess
import sys
import time

if sys.argv[1] == "child":
    time.sleep(5)
else:
    child = subprocess.Popen([sys.executable, __file__, "child"])
    Path(sys.argv[1]).write_text(str(child.pid))
    print(json.dumps({"version": 1, "ok": True, "data": {}}))
