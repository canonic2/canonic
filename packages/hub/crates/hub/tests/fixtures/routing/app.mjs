// Acme routing fixture: redirects, cookies, streaming, a large body and WebSocket pushes.
import crypto from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';

const workspace = process.env.HUB_WORKSPACE_ID;
const sockets = new Set();
const frame = (text) => {
  const payload = Buffer.from(text);
  return Buffer.concat([Buffer.from([0x81, payload.length]), payload]);
};
fs.writeFileSync('hmr.txt', 'initial');
fs.watch('hmr.txt', () => {
  const text = fs.readFileSync('hmr.txt', 'utf8');
  // A watch event can arrive after truncation and before the new bytes.
  if (!text) return;
  for (const socket of sockets) socket.write(frame(`update:${text}`));
});

const server = http.createServer((request, response) => {
  const host = request.headers.host;
  const url = new URL(request.url, `http://${host}`);
  if (url.pathname === '/') {
    response.writeHead(302, {
      'set-cookie': `acme_workspace=${workspace}; Path=/; HttpOnly; SameSite=Lax`,
      location: `http://${host}/landing${url.search}`,
    });
    return response.end();
  }
  if (url.pathname === '/whoami') return response.end(workspace);
  if (url.pathname === '/drop-listener') {
    server.close();
    return response.end('listener closed');
  }
  if (url.pathname === '/headers') return response.end(JSON.stringify(request.headers));
  if (url.pathname === '/echo') {
    response.writeHead(200, {
      'access-control-allow-origin': request.headers.origin || 'null',
      'access-control-allow-credentials': 'true',
    });
    return response.end(`${workspace}:${request.headers.cookie || 'none'}`);
  }
  if (url.pathname === '/stream') {
    response.writeHead(200, { 'content-type': 'text/plain' });
    response.write('first\n');
    const timer = setInterval(() => {
      if (fs.existsSync('release')) {
        clearInterval(timer);
        response.end('second\n');
      }
    }, 20);
    return undefined;
  }
  if (url.pathname === '/large') {
    const chunk = Buffer.alloc(1024 * 1024, 97);
    let remaining = 32;
    response.writeHead(200, { 'content-length': String(chunk.length * remaining) });
    const write = () => {
      while (remaining > 0) {
        remaining -= 1;
        if (!response.write(chunk)) return response.once('drain', write);
      }
      return response.end();
    };
    return write();
  }
  if (url.pathname === '/landing') {
    const other = url.searchParams.get('other') || '';
    response.writeHead(200, { 'content-type': 'text/html' });
    return response.end(`<!doctype html><title>Acme</title><pre id="out">pending</pre><script>
const out = {workspace: ${JSON.stringify(workspace)}, cookie: ${JSON.stringify(request.headers.cookie || 'none')}, host: location.host, opens: 0, messages: []};
const socket = new WebSocket('ws://' + location.host + '/hmr');
socket.onopen = () => { out.opens += 1; };
socket.onclose = () => { out.closed = true; document.getElementById('out').textContent = JSON.stringify(out); };
socket.onmessage = async (event) => {
  out.hmr = event.data;
  out.messages.push(event.data);
  out.other = ${JSON.stringify(other)} ? await fetch(${JSON.stringify(other)}, {credentials: 'include'}).then((r) => r.text(), (e) => 'error:' + e) : 'none';
  document.getElementById('out').textContent = JSON.stringify(out);
};
socket.onerror = () => { document.getElementById('out').textContent = 'websocket_error'; };
</script>`);
  }
  response.writeHead(404).end();
});

server.on('upgrade', (request, socket) => {
  socket.on('error', () => {});
  const accept = crypto
    .createHash('sha1')
    .update(`${request.headers['sec-websocket-key'] || ''}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`)
    .digest('base64');
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  if (request.url === '/duplex') {
    socket.allowHalfOpen = true;
    socket.on('data', (bytes) => socket.write(bytes));
    socket.on('end', () => {
      const timer = setInterval(() => {
        if (fs.existsSync('duplex-release')) {
          clearInterval(timer);
          socket.end('finished');
        }
      }, 20);
      socket.on('close', () => clearInterval(timer));
    });
    return;
  }
  socket.write(frame(`hello:${workspace}`));
  sockets.add(socket);
  socket.on('close', () => sockets.delete(socket));
});
server.listen(Number(process.env.WEB_PORT), '127.0.0.1');
