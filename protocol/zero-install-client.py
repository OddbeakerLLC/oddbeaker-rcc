#!/usr/bin/env python3
"""RCC zero-install reference client — Python 3 standard library ONLY.

Connects to an RCC agent (see protocol/PROTOCOL.md) with nothing installed:
TLS with a manual SHA-256 certificate-fingerprint pin (stop on mismatch),
WebSocket upgrade with the pairing token as a Bearer header, then one
JSON-RPC 2.0 message per WebSocket text frame.

Usage:
  python3 zero-install-client.py <host> <port> <token-file> <sha256-fingerprint> ping
  python3 zero-install-client.py <host> <port> <token-file> <sha256-fingerprint> list_displays
  python3 zero-install-client.py <host> <port> <token-file> <sha256-fingerprint> screenshot [out.jpg]
  python3 zero-install-client.py <host> <port> <token-file> <sha256-fingerprint> call <method> [json-params]

The token is read from the file (or RCC_TOKEN env) and is never printed.
This file is a convenience: the protocol is small enough to reimplement from
the spec in docs/ZERO-INSTALL.md in well under 100 lines.
"""
import base64, hashlib, json, os, socket, ssl, struct, sys


def connect(host, port, token, expected_fp):
    raw = socket.create_connection((host, int(port)), timeout=10)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE  # self-signed agent cert; pinned below
    tls = ctx.wrap_socket(raw, server_hostname=host)
    fp = hashlib.sha256(tls.getpeercert(binary_form=True)).hexdigest()
    if fp != expected_fp.strip().lower().replace(":", ""):
        tls.close()
        sys.exit(f"FINGERPRINT MISMATCH: expected {expected_fp}, got {fp} — "
                 "stop, do not send the token, report this.")
    key = base64.b64encode(os.urandom(16)).decode()
    req = (f"GET / HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\n"
           f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\n"
           f"Sec-WebSocket-Version: 13\r\nAuthorization: Bearer {token}\r\n\r\n")
    tls.sendall(req.encode())
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = tls.recv(4096)
        if not chunk:
            sys.exit("connection closed during handshake")
        buf += chunk
    head, buf = buf.split(b"\r\n\r\n", 1)
    if b" 101 " not in head.split(b"\r\n")[0]:
        sys.exit(f"handshake failed (bad token or not an RCC agent): "
                 f"{head.split(chr(13).encode())[0].decode(errors='replace')}")
    accept = base64.b64encode(hashlib.sha1(
        key.encode() + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11".encode()
    ).digest()).decode()
    if accept.encode() not in head:
        sys.exit("handshake failed: bad Sec-WebSocket-Accept")
    return tls, buf


def send_text(tls, text):
    payload = text.encode()
    mask = os.urandom(4)
    header = bytearray([0x81])  # FIN + text opcode; client frames are masked
    n = len(payload)
    if n < 126:
        header.append(0x80 | n)
    elif n < 65536:
        header.append(0x80 | 126)
        header += struct.pack(">H", n)
    else:
        header.append(0x80 | 127)
        header += struct.pack(">Q", n)
    tls.sendall(bytes(header) + mask +
                bytes(b ^ mask[i % 4] for i, b in enumerate(payload)))


def recv_exact(tls, n, buf):
    while len(buf) < n:
        chunk = tls.recv(65536)
        if not chunk:
            sys.exit("connection closed")
        buf += chunk
    return buf[:n], buf[n:]


def recv_text(tls, buf):
    h, buf = recv_exact(tls, 2, buf)
    opcode, ln = h[0] & 0x0F, h[1] & 0x7F
    if ln == 126:
        b2, buf = recv_exact(tls, 2, buf)
        ln = struct.unpack(">H", b2)[0]
    elif ln == 127:
        b8, buf = recv_exact(tls, 8, buf)
        ln = struct.unpack(">Q", b8)[0]
    payload, buf = recv_exact(tls, ln, buf)
    if opcode == 0x8:  # close
        sys.exit("agent closed the connection")
    if opcode == 0x9:  # ping -> pong, then keep reading
        tls.sendall(bytes([0x8A, 0x80]) + os.urandom(4))
        return recv_text(tls, buf)
    if opcode != 0x1:
        return recv_text(tls, buf)
    return payload.decode(), buf


def call(tls, buf, ident, method, params):
    send_text(tls, json.dumps({"jsonrpc": "2.0", "id": ident,
                               "method": method, "params": params}))
    resp, buf = recv_text(tls, buf)
    msg = json.loads(resp)
    if "error" in msg:
        sys.exit(f"{method} failed: {msg['error']}")
    return msg["result"], buf


def main():
    if len(sys.argv) < 6:
        sys.exit(__doc__)
    host, port, token_file, fp, cmd = sys.argv[1:6]
    token = os.environ.get("RCC_TOKEN") or open(token_file).read().strip()
    tls, buf = connect(host, port, token, fp)
    ident, results = 0, {}
    def rpc(method, params):
        nonlocal ident, buf
        ident += 1
        result, buf = call(tls, buf, ident, method, params)
        return result
    if cmd == "ping":
        print(json.dumps(rpc("ping", {})))
    elif cmd == "list_displays":
        print(json.dumps(rpc("list_displays", {})))
    elif cmd == "screenshot":
        shot = rpc("screenshot", {})
        out = sys.argv[6] if len(sys.argv) > 6 else "screenshot.jpg"
        with open(out, "wb") as f:
            f.write(base64.b64decode(shot["data_base64"]))
        print(f"saved {out} ({shot['width']}x{shot['height']} {shot['format']})")
    elif cmd == "call":
        method = sys.argv[6]
        params = json.loads(sys.argv[7]) if len(sys.argv) > 7 else {}
        print(json.dumps(rpc(method, params)))
    else:
        sys.exit(f"unknown command {cmd}")


if __name__ == "__main__":
    main()
