def __workflow_invoke():
    import inspect
    import json
    import sys

    data = json.load(sys.stdin.buffer)
    result = main(**data["input"])
    if inspect.isawaitable(result):
        import asyncio
        result = asyncio.run(result)
    payload = json.dumps(result, allow_nan=False, separators=(",", ":"))
    sys.stdout.flush()
    sys.stdout.buffer.write((data["tag"] + payload + "\n").encode("utf-8"))
    sys.stdout.buffer.flush()


__workflow_invoke()
