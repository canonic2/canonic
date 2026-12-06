import { execFile } from 'node:child_process';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { parseArgs, promisify } from 'node:util';
import { isDeliveryId, isProviderEventId } from './provider-receiver.mjs';

const exec = promisify(execFile);
const receiptFields = ['provider', 'event_id', 'delivery_id'];
const recordFields = ['id', 'at', 'method', 'path', 'endpoint', 'routeId', 'connector', 'result', 'latencyMs'];

function hasFields(object, fields) {
  return Boolean(object) && typeof object === 'object' && !Array.isArray(object)
    && Object.keys(object).length === fields.length && fields.every((field) => Object.hasOwn(object, field));
}

function requireCondition(value, message) {
  if (!value) throw new Error(message);
}

/** Correlate a provider console event and verified receiver receipt with its exact Hub record. */
export async function verifyProviderDelivery(receipt, expected, lookup) {
  const { provider, event, route, connector, workspace } = expected;
  requireCondition(isProviderEventId(provider, event), 'Supply the event ID from the selected provider sandbox.');
  for (const value of [route, connector, workspace]) {
    requireCondition(typeof value === 'string' && value.trim(), 'Supply the expected route ID, connector ID and workspace label.');
  }
  requireCondition(hasFields(receipt, receiptFields) && receipt.provider === provider
    && receipt.event_id === event && isDeliveryId(receipt.delivery_id),
  'The verified receipt must identify the selected provider event and its Hub delivery.');

  const delivery = receipt.delivery_id;
  const path = `/webhook/${provider}`;
  const { deliveries } = await lookup(delivery);
  requireCondition(Array.isArray(deliveries), 'Hub returned an invalid delivery list.');
  const matches = deliveries.filter((record) => record?.id === delivery);
  requireCondition(matches.length === 1, 'Hub did not return exactly one record for the receipt delivery ID.');
  const [record] = matches;
  requireCondition(hasFields(record, recordFields) && hasFields(record.endpoint, ['id', 'name'])
    && hasFields(record.connector, ['id', 'workspaceLabel']) && hasFields(record.result, ['kind', 'status', 'label']),
  'The delivery does not match the redacted controller record shape.');
  requireCondition(record.method === 'POST' && record.path === path && record.routeId === route,
    'The delivery used a different provider route.');
  requireCondition(record.connector.id === connector && record.connector.workspaceLabel === workspace,
    'The delivery reached a different connector or workspace.');
  requireCondition(record.result.kind === 'delivered' && record.result.status === 202 && record.result.label === '202 Accepted',
    'The receiver did not return an accepted delivery.');
  requireCondition(typeof record.endpoint.id === 'string' && typeof record.endpoint.name === 'string'
    && typeof record.at === 'string' && Number.isFinite(Date.parse(record.at))
    && (record.latencyMs === null || (Number.isInteger(record.latencyMs) && record.latencyMs >= 0)),
  'The redacted delivery metadata is invalid.');

  return { provider, event_id: event, delivery_id: delivery, at: record.at, route_id: route,
    connector_id: connector, workspace_label: workspace, path, status: 202 };
}

export async function verifyProviderDeliveryCommand(argv, runHub = exec) {
  const { values } = parseArgs({ args: argv, options: {
    controller: { type: 'string' }, 'controller-ca': { type: 'string' }, project: { type: 'string' }, provider: { type: 'string' },
    event: { type: 'string' }, route: { type: 'string' }, connector: { type: 'string' },
    workspace: { type: 'string' }, receipt: { type: 'string' },
  } });
  requireCondition(values.project && values.receipt, 'Supply --project and a --receipt JSON file.');
  const receipt = await readFile(values.receipt, 'utf8').then(JSON.parse).catch(() => {
    throw new Error('The receiver receipt must be a readable JSON file.');
  });
  const lookup = async (delivery) => {
    const args = ['--json', 'proxy', 'deliveries', '--remote-project', values.project, '--query', delivery];
    if (values.controller) args.push('--controller', values.controller);
    if (values['controller-ca']) args.push('--controller-ca', values['controller-ca']);
    const { stdout } = await runHub('hub', args, { timeout: 20_000, maxBuffer: 256 * 1024 }).catch(() => {
      throw new Error('Hub could not retrieve the project delivery. Check the controller origin, certificate trust, saved sign-in and project access.');
    });
    let response;
    try { response = JSON.parse(stdout); } catch { throw new Error('Hub returned invalid JSON.'); }
    requireCondition(response?.ok === true && response.data, 'Hub did not return a successful delivery response.');
    return response.data;
  };
  const evidence = await verifyProviderDelivery(receipt, values, lookup);
  return { project_id: values.project, ...evidence };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  verifyProviderDeliveryCommand(process.argv.slice(2))
    .then((evidence) => console.log(JSON.stringify(evidence)))
    .catch((error) => { console.error(error.message); process.exitCode = 1; });
}
