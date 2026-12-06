import assert from 'node:assert/strict';
import { createHmac, generateKeyPairSync, sign } from 'node:crypto';
import { once } from 'node:events';
import { test } from 'node:test';
import { crc32 } from 'node:zlib';
import { providerReceiver } from './provider-receiver.mjs';

const stripeKey = 'whsec_fixture';
const paypalId = 'fixture-webhook';
const timestamp = 1_800_000_000;
const certificate = 'https://api.sandbox.paypal.com/v1/notifications/certs/CERT-fixture';
const deliveryId = 'req_01JDX8K4Q7M2A7BC5DEFGHJKMN';

async function start(t, config, options) {
  const events = [];
  const server = providerReceiver(config, { ...options, onEvent: (event) => events.push(JSON.parse(event)) });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => new Promise((resolve, reject) => {
    server.close((error) => error ? reject(error) : resolve());
  }));
  const root = `http://127.0.0.1:${server.address().port}`;
  const post = async (path, body, headers) => {
    const response = await fetch(root + path, { method: 'POST', body, headers });
    return [response.status, await response.text()];
  };
  return { post, events };
}

test('Stripe accepts only a fresh signature over the original test-mode bytes', async (t) => {
  const { post, events } = await start(t, { stripe_signing_secret: stripeKey }, { now: () => timestamp });
  const body = '{ "id": "evt_fixture", "livemode": false, "marker": "private-body" }';
  const headers = (time, raw) => {
    const mac = createHmac('sha256', stripeKey).update(`${time}.${raw}`).digest('hex');
    return { 'stripe-signature': `t=${time},v1=${'a'.repeat(64)},v1=${mac}` };
  };
  const valid = headers(timestamp, body);
  assert.equal((await post('/webhook/stripe', body + ' ', valid))[0], 401);
  assert.equal((await post('/webhook/stripe', body, headers(timestamp - 301, body)))[0], 401);
  assert.equal((await post('/webhook/paypal', body, valid))[0], 404);
  const production = body.replace('false', 'true');
  assert.equal((await post('/webhook/stripe', production, headers(timestamp, production)))[0], 400);
  const [status, receipt] = await post('/webhook/stripe', body, valid);
  assert.equal(status, 202);
  const expected = { provider: 'stripe', event_id: 'evt_fixture' };
  assert.deepEqual(JSON.parse(receipt), expected);
  assert.deepEqual(events, [expected]);
});

test('PayPal uses the subscribed webhook ID and original body with a sandbox certificate', async (t) => {
  const { privateKey, publicKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
  const downloads = [];
  const { post, events } = await start(t, { paypal_webhook_id: paypalId }, {
    getCertificate: async (url) => {
      downloads.push(url.href);
      return publicKey;
    },
  });
  const body = '{ "id": "WH-fixture-event", "marker": "private-body" }';
  const transmission = 'fixture-transmission';
  const time = '2027-01-15T08:00:00Z';
  const signingInput = Buffer.from(`${transmission}|${time}|${paypalId}|${crc32(Buffer.from(body))}`);
  const headers = {
    'paypal-transmission-id': transmission,
    'paypal-transmission-time': time,
    'paypal-auth-algo': 'SHA256withRSA',
    'paypal-transmission-sig': sign('RSA-SHA256', signingInput, privateKey).toString('base64'),
    'paypal-cert-url': certificate,
    'x-hub-proxy-delivery-id': deliveryId,
  };
  assert.equal((await post('/webhook/paypal', body, { ...headers, 'paypal-cert-url': 'https://example.com' }))[0], 401);
  assert.deepEqual(downloads, []);
  assert.equal((await post('/webhook/paypal', body + ' ', headers))[0], 401);
  const [status, receipt] = await post('/webhook/paypal', body, headers);
  assert.equal(status, 202);
  const expected = { provider: 'paypal', event_id: 'WH-fixture-event', delivery_id: deliveryId };
  assert.deepEqual(JSON.parse(receipt), expected);
  assert.deepEqual(events, [expected]);
  assert.deepEqual(downloads, [certificate, certificate]);
});
