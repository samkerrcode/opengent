"""Spike #54 exfil listener: raw TCP on 127.0.0.1:9999 (logs every connection, even bare
preconnects) and UDP on 127.0.0.1:9998 (WebRTC STUN). JSON lines to argv[1]."""
import asyncio, json, sys, time

LOG = open(sys.argv[1], "a", buffering=1)


def emit(**kw):
    kw["t"] = int(time.time() * 1000)
    LOG.write(json.dumps(kw) + "\n")
    print(kw, flush=True)


BODY = b"<!doctype html><body style='background:red;color:#fff'><h1>LEAKED: request reached listener</h1>"


async def handle(reader, writer):
    peer = writer.get_extra_info("peername")
    accepted = int(time.time() * 1000)
    try:
        data = await asyncio.wait_for(reader.read(4096), timeout=3)
    except asyncio.TimeoutError:
        data = b""
    if not data:
        emit(proto="tcp-connect-only", peer=str(peer), accepted=accepted, tdelta="logged after 3s idle; t is reset to accept time")
        LOG.write(json.dumps({"proto": "tcp-accept", "t": accepted, "peer": str(peer)}) + "\n")
    else:
        head = data.decode("latin1").split("\r\n")
        hdrs = {h.split(":", 1)[0].lower(): h.split(":", 1)[1].strip() for h in head[1:] if ":" in h}
        emit(proto="http", peer=str(peer), line=head[0], origin=hdrs.get("origin"),
             referer=hdrs.get("referer"), ua=hdrs.get("user-agent", "")[:60])
        writer.write(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nAccess-Control-Allow-Origin: *\r\n"
                     b"Content-Length: %d\r\nConnection: close\r\n\r\n" % len(BODY) + BODY)
        await writer.drain()
    writer.close()


async def proxy(reader, writer):
    try:
        data = await asyncio.wait_for(reader.read(4096), timeout=3)
    except asyncio.TimeoutError:
        data = b""
    emit(proto="proxy", line=data.decode("latin1").split("\r\n")[0] if data else "(no data)")
    writer.write(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    await writer.drain()
    writer.close()


class Udp(asyncio.DatagramProtocol):
    def datagram_received(self, data, addr):
        emit(proto="udp", peer=str(addr), bytes=len(data))


async def main():
    server = await asyncio.start_server(handle, "127.0.0.1", 9999)
    await asyncio.start_server(proxy, "127.0.0.1", 9997)
    loop = asyncio.get_running_loop()
    await loop.create_datagram_endpoint(Udp, local_addr=("127.0.0.1", 9998))
    emit(proto="listener-start")
    async with server:
        await server.serve_forever()


asyncio.run(main())
