import assert from 'node:assert/strict';
import { createHash, createHmac, sign } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import { crc32 } from 'node:zlib';

const [callbackUrl = 'http://127.0.0.1:18081/callback', webhookUrl = 'http://127.0.0.1:18082/webhook', paypalKey] =
  process.argv.slice(2);
const digest = (value) => createHash('sha256').update(value).digest('hex');
const suppliedId = 'req_00000000000000000000000000';

async function expectReceipt(response, provider, eventId) {
  assert.equal(response.status, 202);
  const deliveryId = response.headers.get('x-hub-proxy-delivery-id');
  assert.match(deliveryId, /^req_[A-Z0-9]{26}$/);
  assert.notEqual(deliveryId, suppliedId);
  assert.deepEqual(await response.json(), { provider, event_id: eventId, delivery_id: deliveryId });
  console.log(`Verified ${provider} fixture delivery ${deliveryId}`);
}

test('callback reaches its receiver with the original query', async () => {
  const query = 'state=a%2Fb+c&code=synthetic&state=second';
  const response = await fetch(`${callbackUrl}?${query}`, { signal: AbortSignal.timeout(5000) });
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), {
    receiver: 'callback',
    method: 'GET',
    path: '/callback',
    query_sha256: digest(query),
    body_sha256: digest(''),
    body_bytes: 0,
    signature_sha256: [],
  });
});

test('webhook reaches its receiver with the original bytes and signature header', async () => {
  const stripe = new URL(webhookUrl).pathname === '/webhook/stripe';
  const body = stripe ? '{ "id": "evt_proxyfixture", "livemode": false }' : Buffer.from([0, 13, 10, 128, 255]);
  const timestamp = stripe ? Math.floor(Date.now() / 1000) : 1;
  const key = stripe ? 'whsec_proxyfixture' : 'fixture-only-signing-key';
  const signature = `t=${timestamp},v1=${createHmac('sha256', key).update(`${timestamp}.`).update(body).digest('hex')}`;
  const headers = stripe ? { 'content-type': 'application/json', 'stripe-signature': signature,
    'x-hub-proxy-delivery-id': suppliedId }
    : { 'content-type': 'application/octet-stream', 'x-fixture-signature': signature };
  const response = await fetch(webhookUrl, {
    method: 'POST',
    headers,
    body,
    signal: AbortSignal.timeout(5000),
  });
  if (stripe) {
    await expectReceipt(response, 'stripe', 'evt_proxyfixture');
    return;
  }
  assert.equal(response.status, 202);
  assert.deepEqual(await response.json(), {
    receiver: 'webhook',
    method: 'POST',
    path: '/webhook',
    query_sha256: digest(''),
    body_sha256: digest(body),
    body_bytes: body.byteLength,
    signature_sha256: [digest(signature)],
  });
});

if (paypalKey) test('PayPal reaches its receiver with the original signed event', async () => {
  const eventId = 'WH-proxyfixture';
  const body = Buffer.from(`{ "id": "${eventId}", "marker": "private-body" }`);
  const transmissionId = 'fixture-transmission';
  const time = new Date().toISOString();
  const signingInput = Buffer.from(`${transmissionId}|${time}|fixture-webhook|${crc32(body)}`);
  const signature = sign('RSA-SHA256', signingInput, await readFile(paypalKey)).toString('base64');
  const response = await fetch(new URL('/webhook/paypal', webhookUrl), {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      'paypal-transmission-id': transmissionId,
      'paypal-transmission-time': time,
      'paypal-auth-algo': 'SHA256withRSA',
      'paypal-transmission-sig': signature,
      'paypal-cert-url': 'https://api.sandbox.paypal.com/v1/notifications/certs/CERT-fixture',
      'x-hub-proxy-delivery-id': suppliedId,
    },
    body,
    signal: AbortSignal.timeout(5000),
  });
  await expectReceipt(response, 'paypal', eventId);
});
