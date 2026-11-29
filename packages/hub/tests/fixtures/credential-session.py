"""Start the fixture credential manager inside an owned session, then close it."""
import json
import os
import subprocess
import sys

binary, project, user, *stores = sys.argv[1:]
# Session environments deliberately replace HUB_* values. Restore only this
# fixture's private overrides; the host credential store must never be selected.
os.environ["HUB_TEST_USER_DIR"] = user
store = stores[0] if stores else "memory"
assert store == "memory" or store.startswith("fixture:")
os.environ["HUB_TEST_CREDENTIAL_STORE"] = store
subprocess.run([binary, "mcp", "auth", "headers"], check=True,
               stdout=subprocess.DEVNULL)
print("credential-manager-ready", flush=True)
assert sys.stdin.readline().strip() == "close"
result = subprocess.run([binary, "--json", "--project", project,
                         "workspace", "remove", "-w", "acme", "--keep", "checkout",
                         "--keep", "branches", "--keep", "data"],
                        check=True, capture_output=True)
assert json.loads(result.stdout)["data"]["closing"] is True
