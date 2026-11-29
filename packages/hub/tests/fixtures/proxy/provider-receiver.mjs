import { createHmac, timingSafeEqual, verify } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { fileURLToPath } from 'node:url';
import { crc32 } from 'node:zlib';

const maxBodyBytes = 2 * 1024 * 1024;
const maxCertificateBytes = 32 * 1024;
const stripeWindowSeconds = 300;
const signers = {
  '/webhook/stripe': { key: 'stripe_signing_secret', id: /^evt_[A-Za-z0-9]{1,128}$/ },
  '/webhook/paypal': { key: 'paypal_webhook_id', id: /^WH-[A-Za-z0-9-]{1,128}$/ },
};
const certificateHosts = new Set(['api.sandbox.paypal.com', 'api-m.sandbox.paypal.com']);
const deliveryIdFormat = /^req_[0123456789ABCDEFGHJKMNPQRSTVWXYZ]{26}$/;

export function isProviderEventId(provider, id) {
  return typeof id === 'string' && Boolean(signers[`/webhook/${provider}`]?.id.test(id));
}

export function isDeliveryId(id) {
  return typeof id === 'string' && deliveryIdFormat.test(id);
}

async function readBounded(stream, maximum) {
  const chunks = [];
  let length = 0;
  for await (const chunk of stream) {
    length += chunk.byteLength;
    if (length > maximum) return null;
    chunks.push(chunk);
  }
  return Buffer.concat(chunks, length);
}

function stripeSignature(headers, body, key, now) {
  const values = headers['stripe-signature']?.flatMap((header) => header.split(',')) ?? [];
  const timestamps = values.filter((value) => /^t=\d+$/.test(value));
  if (timestamps.length !== 1) return false;
  const timestamp = timestamps[0].slice(2);
  if (Math.abs(now - Number(timestamp)) > stripeWindowSeconds) return false;
  const expected = createHmac('sha256', key).update(`${timestamp}.`).update(body).digest();
  return values.some((value) => /^v1=[a-f0-9]{64}$/i.test(value)
    && timingSafeEqual(expected, Buffer.from(value.slice(3), 'hex')));
}

function singleHeader(headers, name, format) {
  const values = headers[`paypal-${name}`];
  return values?.length === 1 && format.test(values[0]) ? values[0] : undefined;
}

async function paypalSignature(headers, body, webhookId, getCertificate) {
  const transmissionId = singleHeader(headers, 'transmission-id', /^[a-z0-9-]{1,128}$/i);
  const timestamp = singleHeader(headers, 'transmission-time', /^[0-9TZ:+.\-]{1,40}$/);
  const algorithm = singleHeader(headers, 'auth-algo', /^SHA256withRSA$/);
  const signature = singleHeader(headers, 'transmission-sig', /^[A-Za-z0-9+/]{1,2048}={0,2}$/);
  const suppliedUrl = singleHeader(headers, 'cert-url', /^https:\/\/\S{1,256}$/);
  const url = suppliedUrl && URL.parse(suppliedUrl);
  if (!transmissionId || !timestamp || !algorithm || !signature || !url
    || !certificateHosts.has(url.hostname) || url.port || url.username || url.password
    || url.search || url.hash || !/^\/v1\/notifications\/certs\/CERT-[a-z0-9-]{1,128}$/i.test(url.pathname)) {
    return false;
  }
  const certificate = await getCertificate(url);
  const message = Buffer.from(`${transmissionId}|${timestamp}|${webhookId}|${crc32(body)}`);
  return verify('RSA-SHA256', message, certificate, Buffer.from(signature, 'base64'));
}

async function fetchCertificate(url) {
  const response = await fetch(url, { redirect: 'error', signal: AbortSignal.timeout(3_000) });
  if (!response.ok || !response.body) {
    await response.body?.cancel();
    throw new Error('PayPal certificate unavailable');
  }
  const certificate = await readBounded(response.body, maxCertificateBytes);
  if (!certificate) throw new Error('PayPal certificate exceeds size limit');
  return certificate;
}

export function providerReceiver(config, { getCertificate = fetchCertificate, onEvent = console.log,
  now = () => Math.floor(Date.now() / 1000) } = {}) {
  const stripeKey = config.stripe_signing_secret;
  const paypalId = config.paypal_webhook_id;
  if (!((typeof stripeKey === 'string' && /^whsec_[A-Za-z0-9]{1,128}$/.test(stripeKey)) || stripeKey === undefined)
    || !((typeof paypalId === 'string' && /^[A-Za-z0-9-]{1,128}$/.test(paypalId)) || paypalId === undefined)
    || !Object.values(signers).some(({ key }) => config[key])) {
    throw new Error('Configure a Stripe sandbox signing secret or a PayPal sandbox webhook ID');
  }

  async function receive(request, response) {
    const path = request.url.split('?', 1)[0];
    if (path === '/health' && request.method === 'GET') {
      response.writeHead(204).end();
      return;
    }
    const signer = Object.hasOwn(signers, path) && signers[path];
    if (!signer || !config[signer.key]) {
      response.writeHead(404).end();
      return;
    }
    if (request.method !== 'POST') {
      response.writeHead(405, { allow: 'POST' }).end();
      return;
    }
    const body = await readBounded(request.iterator({ destroyOnReturn: false }), maxBodyBytes);
    if (!body) {
      response.writeHead(413, { connection: 'close' }).end();
      return;
    }
    const stripe = signer.key === 'stripe_signing_secret';
    const valid = stripe ? stripeSignature(request.headersDistinct, body, stripeKey, now())
      : await paypalSignature(request.headersDistinct, body, paypalId, getCertificate);
    if (!valid) {
      response.writeHead(401).end();
      return;
    }
    let event;
    try {
      event = JSON.parse(body);
    } catch {
      response.writeHead(400).end();
      return;
    }
    if (typeof event?.id !== 'string' || !signer.id.test(event.id) || (stripe && event.livemode !== false)) {
      response.writeHead(400).end();
      return;
    }
    const deliveryIds = request.headersDistinct['x-hub-proxy-delivery-id'];
    const deliveryId = deliveryIds?.length === 1 && isDeliveryId(deliveryIds[0]) ? deliveryIds[0] : undefined;
    const receipt = JSON.stringify({ provider: stripe ? 'stripe' : 'paypal', event_id: event.id, delivery_id: deliveryId });
    onEvent(receipt);
    response.writeHead(202, { 'content-type': 'application/json', 'cache-control': 'no-store' }).end(receipt);
  }

  return createServer({ requestTimeout: 30_000 }, (request, response) => {
    receive(request, response).catch(() => response.writeHead(503).end());
  });
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const config = await readFile('/run/secrets/provider_fixture', 'utf8').then(JSON.parse).catch(() => null);
  if (!config || typeof config !== 'object') throw new Error('Invalid provider fixture configuration');
  providerReceiver(config).listen(8080, '0.0.0.0');
}
