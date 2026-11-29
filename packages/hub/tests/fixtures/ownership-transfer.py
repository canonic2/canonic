"""An untrusted native peer submits a birth-correct transfer to a test guard."""
import json
import socket
import sys

payload = json.loads(sys.stdin.readline())
with socket.socket(socket.AF_UNIX) as client:
    client.settimeout(5)
    client.connect(sys.argv[1])
    client.sendall(json.dumps(payload).encode())
    client.shutdown(socket.SHUT_WR)
    print("sent", flush=True)
    print(client.recv(1)[0], flush=True)
