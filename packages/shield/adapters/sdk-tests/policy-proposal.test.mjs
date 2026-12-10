import assert from 'node:assert/strict';
import test from 'node:test';
import { applyArguments } from './policy-proposal.mjs';

const args = { proposal_id: 'acme-review' };
const payload = JSON.stringify({ data: { apply_arguments: args } });

test('finds apply arguments in a JSON string', () => {
  assert.deepEqual(applyArguments([payload]), args);
});

test('finds apply arguments after a Codex text header', () => {
  const result = `Wall time: 0.01 seconds\nOutput:\n${payload}`;
  assert.deepEqual(applyArguments([result]), args);
});

test('finds the first proposal across Gemini 0.73.0 MCP text blocks', () => {
  const block = (text, resource) =>
    `<untrusted_context>\n${text}\n</untrusted_context>\nResource Link: shield://${resource}`;
  const result = [
    block('{"result":"prepared"}', 'status'),
    block(payload, 'proposal'),
    block('{"apply_arguments":{"proposal_id":"acme-later"}}', 'later'),
  ].join('\n');
  assert.deepEqual(applyArguments([result]), args);
});

test('finds apply arguments after stray opening braces in prose', () => {
  const result = `Use { for an object. Malformed example: {"key":\n${payload}\nEnd of result`;
  assert.deepEqual(applyArguments([result]), args);
});

test('ignores escaped quotes, backslashes and braces inside JSON strings', () => {
  const apply = { ...args, reason: 'Read "{" and "}" from C:\\fixtures\\' };
  const result = JSON.stringify({ summary: 'An unmatched } and a " quote', apply_arguments: apply });
  assert.deepEqual(applyArguments([`Output:\n${result}\nDone`]), apply);
});

test('bounds malformed unclosed openings before a valid untrusted_context block', () => {
  const malformed = `<untrusted_context>\n${'{"k":'.repeat(2000)}\n</untrusted_context>`;
  const valid = `<untrusted_context>\n${payload}\n</untrusted_context>\nResource Link: shield://proposal`;
  assert.deepEqual(applyArguments([`${malformed}\n${valid}`]), args);
});

test('skips falsy and non-object apply_arguments placeholders until a real object', () => {
  const placeholders = [
    { apply_arguments: false },
    { apply_arguments: 0 },
    { apply_arguments: '' },
    { apply_arguments: null },
    { apply_arguments: ['not-an-object'] },
    `{"apply_arguments": ""}\n${payload}`,
  ];
  assert.deepEqual(applyArguments(placeholders), args);
});
