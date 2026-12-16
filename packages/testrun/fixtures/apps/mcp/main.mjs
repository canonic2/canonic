import {createInterface} from 'node:readline';

const send = value => process.stdout.write(JSON.stringify(value) + '\n');
const reply = (id, result) => send({jsonrpc: '2.0', id, result});
const tools = [{
  name: 'greet',
  description: 'Greet an Acme contact',
  inputSchema: {type: 'object', properties: {name: {type: 'string'}}, required: ['name']},
  outputSchema: {type: 'object', properties: {greeting: {type: 'string'}}, required: ['greeting']},
}];
for await (const line of createInterface({input: process.stdin})) {
  let request;
  try { request = JSON.parse(line); }
  catch { send({jsonrpc: '2.0', id: null, error: {code: -32700, message: 'Invalid JSON'}}); continue; }
  const {id, method, params} = request;
  if (id === undefined) continue;
  if (method === 'initialize') {
    reply(id, {protocolVersion: params.protocolVersion, capabilities: {tools: {}}, serverInfo: {name: 'acme-fixture', version: '1.0.0'}});
  } else if (method === 'ping') {
    reply(id, {});
  } else if (method === 'tools/list') {
    reply(id, {tools});
  } else if (method === 'tools/call' && params?.name === 'greet') {
    if (typeof params.arguments?.name !== 'string' || !params.arguments.name.trim()) {
      reply(id, {isError: true, content: [{type: 'text', text: 'Acme name is required'}]});
    } else {
      const greeting = `Hello ${params.arguments.name}`;
      reply(id, {content: [{type: 'text', text: greeting}], structuredContent: {greeting}});
    }
  } else {
    send({jsonrpc: '2.0', id, error: {code: -32601, message: 'Unknown Acme method or tool'}});
  }
}
