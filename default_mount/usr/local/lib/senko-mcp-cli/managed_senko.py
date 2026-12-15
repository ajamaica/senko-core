"""Senko managed MCP bridge. Credentials stay in the native app and backend."""
import json
import subprocess
import sys

# The app may refresh its token and then wait two minutes for a price lookup and
# a run. This limit sits above that and below senko-mcp-cli's 300 s reply timeout.
TIMEOUT = 280
PAID_TOOLS = {"run", "web_search", "web_read"}
UNAVAILABLE = "Senko web tools are unavailable. Use the Senko model and check your subscription."
# Keep identical to the apps' lost-reply text.
REPLY_LOST = (
    "The reply from Senko tools was lost, so the outcome of this call is unknown. "
    "It may have run and been charged: do not repeat it or use another offering for the same work unless the user agrees. "
    "list_runs shows it only if Senko saved it, so an empty list does not rule out a charge."
)


def paid(request):
    params = request.get("params")
    name = params.get("name") if isinstance(params, dict) else None
    return (request.get("method") == "tools/call" and isinstance(name, str)
            and name in PAID_TOOLS)


for line in sys.stdin:
    request = None
    try:
        request = json.loads(line)
        if not isinstance(request, dict):
            continue
        if "id" not in request:
            continue
        result = subprocess.run(
            ["senko-model-use", "managed-mcp", "--json", json.dumps(request)],
            capture_output=True, text=True, timeout=TIMEOUT,
        )
        reply = json.loads(result.stdout)
        if reply.get("jsonrpc") != "2.0":
            raise ValueError()
    except subprocess.TimeoutExpired:
        # The app was still waiting, so a paid run may have gone through.
        if paid(request):
            reply = {"jsonrpc": "2.0", "id": request.get("id"),
                     "result": {"content": [{"type": "text", "text": REPLY_LOST}], "isError": True}}
        else:
            reply = {"jsonrpc": "2.0", "id": request.get("id"),
                     "error": {"code": -32000, "message": UNAVAILABLE}}
    except Exception:
        reply = {"jsonrpc": "2.0", "id": request.get("id") if isinstance(request, dict) else None,
                 "error": {"code": -32000, "message": UNAVAILABLE}}
    print(json.dumps(reply), flush=True)
