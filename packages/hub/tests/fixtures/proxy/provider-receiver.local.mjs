import { readFile } from 'node:fs/promises';
import { providerReceiver } from './provider-receiver.mjs';

const config = JSON.parse(await readFile('/run/secrets/provider_fixture', 'utf8'));
const publicKey = await readFile('/run/secrets/paypal_fixture_public_key');
const fixtureCertificate = 'https://api.sandbox.paypal.com/v1/notifications/certs/CERT-fixture';

providerReceiver(config, {
  getCertificate: async (url) => {
    if (url.href !== fixtureCertificate) throw new Error('Unknown fixture certificate');
    return publicKey;
  },
}).listen(8080, '0.0.0.0');
