import assert from 'node:assert/strict';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { verifyProviderDelivery, verifyProviderDeliveryCommand } from './verify-provider-delivery.mjs';

const delivery = 'req_01JDX8K4Q7M2A7BC5DEFGHJKMN';
const at = '2026-11-22T20:00:00Z';

function fixture(provider, event) {
  const expected = { provider, event, route: `${provider}-webhook-route`, connector: 'fixture-grant', workspace: 'acme' };
  const receipt = { provider, event_id: event, delivery_id: delivery };
  const record = {
    id: delivery, at, method: 'POST', path: `/webhook/${provider}`, routeId: expected.route,
    endpoint: { id: 'endpoint-1', name: 'Fixture payment' },
    connector: { id: expected.connector, workspaceLabel: expected.workspace },
    result: { kind: 'delivered', status: 202, label: '202 Accepted' }, latencyMs: 7,
  };
  return { expected, receipt, record };
}

for (const [provider, event] of [['stripe', 'evt_fixture'], ['paypal', 'WH-fixture']]) {
  test(`correlates the ${provider} event with the intended delivery, route and workspace`, async () => {
    const { expected, receipt, record } = fixture(provider, event);
    const actual = await verifyProviderDelivery(receipt, expected, async (selected) => {
      assert.equal(selected, delivery);
      return { deliveries: [{ ...record, id: 'req_00000000000000000000000000' }, record] };
    });
    assert.deepEqual(actual, { provider, event_id: event, delivery_id: delivery, at, route_id: expected.route,
      connector_id: 'fixture-grant', workspace_label: 'acme', path: `/webhook/${provider}`, status: 202 });
  });
}

test('the verifier command queries the exact receipt using the selected controller and CA', async (t) => {
  const directory = await mkdtemp(join(tmpdir(), 'hub-delivery-fixture-'));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const receiptPath = join(directory, 'stripe.json');
  const { expected, receipt, record } = fixture('stripe', 'evt_fixture');
  await writeFile(receiptPath, JSON.stringify(receipt));
  const controller = 'https://app.example.test:8443';
  const ca = join(directory, 'controller ca.pem');
  const result = await verifyProviderDeliveryCommand([
    '--controller', controller, '--controller-ca', ca, '--project', 'fixture-project',
    '--provider', expected.provider, '--event', expected.event, '--route', expected.route,
    '--connector', expected.connector, '--workspace', expected.workspace, '--receipt', receiptPath,
  ], async (binary, args) => {
    assert.equal(binary, 'hub');
    assert.deepEqual(args, ['--json', 'proxy', 'deliveries', '--remote-project', 'fixture-project',
      '--query', delivery, '--controller', controller, '--controller-ca', ca]);
    return { stdout: JSON.stringify({ ok: true, data: { deliveries: [record] } }) };
  });
  assert.equal(result.project_id, 'fixture-project');
  assert.equal(result.delivery_id, delivery);
});

test('requires a matching provider event and a valid edge-assigned delivery ID before querying Hub', async () => {
  const { expected, receipt } = fixture('stripe', 'evt_fixture');
  const unexpectedLookup = () => assert.fail('unexpected Hub lookup');
  await assert.rejects(verifyProviderDelivery({ ...receipt, event_id: 'evt_other' }, expected, unexpectedLookup), /verified receipt/);
  await assert.rejects(verifyProviderDelivery({ ...receipt, provider: 'paypal' }, expected, unexpectedLookup), /verified receipt/);
  await assert.rejects(verifyProviderDelivery({ ...receipt, delivery_id: 'not-an-id' }, expected, unexpectedLookup), /verified receipt/);
});

test('rejects a substituted route, workspace, or HTTP result and records with private request data', async () => {
  const { expected, receipt, record } = fixture('paypal', 'WH-fixture');
  const lookup = (...deliveries) => async () => ({ deliveries });
  await assert.rejects(verifyProviderDelivery(receipt, expected, lookup()), /exactly one record/);
  await assert.rejects(verifyProviderDelivery(receipt, expected, lookup(record, record)), /exactly one record/);
  await assert.rejects(verifyProviderDelivery(receipt, expected, lookup({ ...record, routeId: 'other' })), /different provider route/);
  await assert.rejects(verifyProviderDelivery(receipt, expected, lookup({ ...record, path: `${record.path}?state=private` })), /different provider route/);
  await assert.rejects(verifyProviderDelivery(receipt, expected, lookup({
    ...record, connector: { ...record.connector, workspaceLabel: 'other' },
  })), /different connector or workspace/);
  await assert.rejects(verifyProviderDelivery(receipt, expected, lookup({
    ...record, result: { kind: 'app_error', status: 401, label: 'App returned 401' },
  })), /did not return an accepted delivery/);
  await assert.rejects(verifyProviderDelivery(receipt, expected, lookup({ ...record, body: 'private' })), /redacted controller record/);
  await assert.rejects(verifyProviderDelivery(receipt, expected, lookup({
    ...record, result: { ...record.result, headers: ['private'] },
  })), /redacted controller record/);
});
