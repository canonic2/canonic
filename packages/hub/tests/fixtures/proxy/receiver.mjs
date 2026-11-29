import { createHash, createHmac, timingSafeEqual } from 'node:crypto';
import { createServer } from 'node:http';

const receiver = process.env.RECEIVER;
const methods = { callback: 'GET', webhook: 'POST' };
if (!Object.hasOwn(methods, receiver)) {
  throw new Error('Select the callback or webhook fixture receiver');
}

const maxBodyBytes = 2 * 1024 * 1024;
const digest = (value) => createHash('sha256').update(value).digest('hex');

async function receive(request, response) {
  const queryStart = request.url.indexOf('?');
  const path = queryStart < 0 ? request.url : request.url.slice(0, queryStart);
  const query = queryStart < 0 ? '' : request.url.slice(queryStart + 1);
  if (path === '/health' && request.method === 'GET') {
    response.writeHead(204).end();
    return;
  }
  if (path !== `/${receiver}`) {
    response.writeHead(404).end();
    return;
  }
  if (request.method !== methods[receiver]) {
    response.writeHead(405, { allow: methods[receiver] }).end();
    return;
  }

  const body = createHash('sha256');
  const hmac = createHmac('sha256', 'fixture-only-signing-key').update('1.');
  let bytes = 0;
  for await (const chunk of request.iterator({ destroyOnReturn: false })) {
    bytes += chunk.byteLength;
    if (bytes > maxBodyBytes) {
      response.writeHead(413, { connection: 'close' }).end();
      return;
    }
    body.update(chunk);
    hmac.update(chunk);
  }

  const signatures = request.headersDistinct['x-fixture-signature'] ?? [];
  if (receiver === 'webhook') {
    const expected = Buffer.from(`t=1,v1=${hmac.digest('hex')}`);
    if (!signatures.some((value) => {
      const supplied = Buffer.from(value);
      return supplied.length === expected.length && timingSafeEqual(supplied, expected);
    })) {
      response.writeHead(401).end();
      return;
    }
  }
  response.writeHead(receiver === 'webhook' ? 202 : 200, {
    'content-type': 'application/json', 'cache-control': 'no-store',
  });
  response.end(JSON.stringify({
    receiver,
    method: request.method,
    path,
    query_sha256: digest(query),
    body_sha256: body.digest('hex'),
    body_bytes: bytes,
    signature_sha256: signatures.map(digest),
  }));
}

createServer({ requestTimeout: 30_000 }, (request, response) => {
  receive(request, response).catch(() => response.destroy());
}).listen(8080, '0.0.0.0');
