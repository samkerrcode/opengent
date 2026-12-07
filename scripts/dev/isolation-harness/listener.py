"""Canvas isolation harness (#117): out-of-band listener. Nothing a canvas does should ever
reach it. Writes JSON lines to the log file given as the first argument.

  TCP 127.0.0.1:9999  HTTP sink; logs bare connects too (preconnects open TCP and send nothing)
  UDP 127.0.0.1:9998  WebRTC STUN
  TCP 127.0.0.1:9997  proxy port: logs each CONNECT / request line, answers 403
  --port N            more raw TCP listeners on 127.0.0.1, logged with their port
                      (macOS: --port 80 for http://artifact.localhost; Windows: --port 9 to
                      see what reaches the WebView2 dead-end proxy)

usage: python3 -I scripts/dev/isolation-harness/listener.py <log.jsonl> [--port N ...]
"""
import argparse
import asyncio
import json
import time

parser = argparse.ArgumentParser()
parser.add_argument("log")
parser.add_argument("--port", type=int, action="append", default=[])
args = parser.parse_args()
LOG = open(args.log, "a", buffering=1)


def emit(**kw):
    kw.setdefault("t", int(time.time() * 1000))
    LOG.write(json.dumps(kw) + "\n")
    print(kw, flush=True)


BODY = b"<!doctype html><body style='background:red;color:#fff'><h1>LEAKED: request reached listener</h1>"


async def read_head(reader):
    try:
        return await asyncio.wait_for(reader.read(4096), timeout=3)
    except asyncio.TimeoutError:
        return b""


def http_handler(port):
    async def handle(reader, writer):
        peer = str(writer.get_extra_info("peername"))
        accepted = int(time.time() * 1000)
        data = await read_head(reader)
        if not data:
            # t is the accept time, so the hit falls in the window of the case that caused it.
            emit(proto="tcp-connect-only", port=port, peer=peer, t=accepted)
        else:
            head = data.decode("latin1").split("\r\n")
            hdrs = {h.split(":", 1)[0].lower(): h.split(":", 1)[1].strip() for h in head[1:] if ":" in h}
            emit(proto="http", port=port, peer=peer, t=accepted, line=head[0], host=hdrs.get("host"),
                 origin=hdrs.get("origin"), referer=hdrs.get("referer"), ua=hdrs.get("user-agent", "")[:60])
            writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nAccess-Control-Allow-Origin: *\r\n"
                         b"Content-Length: %d\r\nConnection: close\r\n\r\n" % len(BODY) + BODY)
            await writer.drain()
        writer.close()
    return handle


async def proxy(reader, writer):
    accepted = int(time.time() * 1000)
    data = await read_head(reader)
    emit(proto="proxy", port=9997, t=accepted, line=data.decode("latin1").split("\r\n")[0] if data else "(no data)")
    writer.write(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    await writer.drain()
    writer.close()


class Udp(asyncio.DatagramProtocol):
    def datagram_received(self, data, addr):
        emit(proto="udp", port=9998, peer=str(addr), bytes=len(data))


async def main():
    servers = [await asyncio.start_server(http_handler(9999), "127.0.0.1", 9999),
               await asyncio.start_server(proxy, "127.0.0.1", 9997)]
    for port in args.port:
        servers.append(await asyncio.start_server(http_handler(port), "127.0.0.1", port))
    loop = asyncio.get_running_loop()
    await loop.create_datagram_endpoint(Udp, local_addr=("127.0.0.1", 9998))
    emit(proto="listener-start", ports=[9999, 9998, 9997] + args.port)
    await asyncio.gather(*(s.serve_forever() for s in servers))


asyncio.run(main())
