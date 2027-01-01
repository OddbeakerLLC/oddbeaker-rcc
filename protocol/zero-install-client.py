#!/usr/bin/env python3
"""RCC zero-install reference client — pure Python 3 standard library.

Drives an rcc-agent's HTTPS REST surface with NOTHING installed: TLS with a
manual SHA-256 certificate-fingerprint pin (stop-on-mismatch BEFORE the token
is sent), `Authorization: Bearer <token>` on every request.

Usage:
  python3 zero-install-client.py --url https://192.168.1.10:9381 \
      --token-file token.txt [--fingerprint <sha256-hex>] ping
  python3 zero-install-client.py ... list_displays
  python3 zero-install-client.py ... screenshot out.jpg [--display 0] [--region x,y,w,h] [--quality 80]
  python3 zero-install-client.py ... call mouse_move '{"x":100,"y":200}'

The token is read from the file (or RCC_TOKEN env) and never printed.
"""
import argparse
import base64
import hashlib
import http.client
import json
import os
import ssl
import sys


def read_token(path: str) -> str:
    if path:
        with open(path) as f:
            return f.read().strip()
    tok = os.environ.get("RCC_TOKEN")
    if not tok:
        sys.exit("error: no --token-file and no RCC_TOKEN env var")
    return tok.strip()


def make_connection(host: str, port: int, expected_fp: str):
    """TLS connection with a manual fingerprint pin. The token is sent only
    after the peer certificate's SHA-256 matches the expected fingerprint."""
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE  # pin by fingerprint, not by CA
    conn = http.client.HTTPSConnection(host, port, context=ctx, timeout=15)
    if expected_fp:
        # Force the handshake now and check the pin before any request.
        conn.connect()
        der = conn.sock.getpeercert(True)
        fp = hashlib.sha256(der).hexdigest()
        if fp != expected_fp.lower():
            conn.close()
            sys.exit(
                f"FINGERPRINT MISMATCH: expected {expected_fp}, server presented {fp}.\n"
                "This is not the machine you paired with — do NOT send the token."
            )
    return conn


def request(conn, method: str, path: str, body=None, token: str = ""):
    headers = {"Authorization": f"Bearer {token}"}
    payload = json.dumps(body) if body is not None else None
    conn.request(method, path, body=payload, headers=headers)
    resp = conn.getresponse()
    data = resp.read()
    return resp.status, data


def main() -> None:
    p = argparse.ArgumentParser(add_help=True)
    p.add_argument("--url", required=True, help="https://host:port of the agent")
    p.add_argument("--token-file", default=None)
    p.add_argument("--fingerprint", default=None, help="expected cert SHA-256 (hex); mismatch aborts")
    p.add_argument("command", choices=["ping", "list_displays", "screenshot", "call"])
    p.add_argument("arg", nargs="?", default=None, help="screenshot out.jpg | call method")
    p.add_argument("arg2", nargs="?", default=None, help="call: params as a JSON object literal")
    p.add_argument("--display", type=int, default=None)
    p.add_argument("--all", action="store_true", dest="all_displays", help="screenshot every display")
    p.add_argument("--region", default=None, help="x,y,width,height")
    p.add_argument("--quality", type=int, default=None)
    args = p.parse_args()

    rest = args.url.removeprefix("https://").removeprefix("http://")
    host, _, port = rest.partition(":")
    port = int(port or 9381)
    token = read_token(args.token_file)

    conn = make_connection(host, port, args.fingerprint or "")
    try:
        if args.command == "ping":
            status, data = request(conn, "GET", "/ping", token=token)
            print(json.dumps(json.loads(data), indent=2) if status == 200 else f"HTTP {status}: {data.decode()}")
            sys.exit(0 if status == 200 else 1)
        if args.command == "list_displays":
            status, data = request(conn, "GET", "/displays", token=token)
            print(json.dumps(json.loads(data), indent=2) if status == 200 else f"HTTP {status}: {data.decode()}")
            sys.exit(0 if status == 200 else 1)
        if args.command == "screenshot":
            body = {}
            if args.all_displays:
                body["display"] = "all"
            elif args.display is not None:
                body["display"] = args.display
            if args.region:
                x, y, w, h = (int(v) for v in args.region.split(","))
                body["region"] = {"x": x, "y": y, "width": w, "height": h}
            if args.quality:
                body["quality"] = args.quality
            status, data = request(conn, "POST", "/screenshot", body, token)
            if status != 200:
                print(f"HTTP {status}: {data.decode()}")
                sys.exit(1)
            result = json.loads(data)
            if isinstance(result, list):  # display:"all"
                out = args.arg or "."
                os.makedirs(out, exist_ok=True)
                for shot in result:
                    out = args.arg or "."
                    path = os.path.join(out, f"screenshot-{shot['display']}.jpg")
                    with open(path, "wb") as f:
                        f.write(base64.b64decode(shot["data_base64"]))
                    print(f"wrote {path} ({shot['width']}x{shot['height']}, display {shot['display']})")
            else:
                out = args.arg or "screenshot.jpg"
                with open(out, "wb") as f:
                    f.write(base64.b64decode(result["data_base64"]))
                print(f"wrote {out} ({result['width']}x{result['height']}, display {result['display']})")
            sys.exit(0)
        if args.command == "call":
            if not args.arg:
                sys.exit("error: call needs a method name")
            method = args.arg
            raw = args.arg2
            params = json.loads(raw) if raw else {}
            status, data = request(conn, "POST", "/input", {"method": method, "params": params}, token)
            print(json.dumps(json.loads(data), indent=2) if status == 200 else f"HTTP {status}: {data.decode()}")
            sys.exit(0 if status == 200 else 1)
    finally:
        conn.close()


if __name__ == "__main__":
    main()
