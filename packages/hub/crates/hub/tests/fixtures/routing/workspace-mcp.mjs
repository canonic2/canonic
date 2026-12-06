import { randomUUID } from 'node:crypto';
import { appendFileSync, existsSync, unlinkSync } from 'node:fs';
import { createServer } from 'node:http';

const workspace = process.env.HUB_WORKSPACE_ID;
const sessions = new Set();
const tool = (name) => ({ name, inputSchema: { type: 'object' }, description: `Acme ${name}` });
appendFileSync('starts', `${workspace}\n`);

createServer(async (request, response) => {
  if (request.url === '/whoami') return response.end(workspace);
  if (request.url === '/sessions') return response.end(String(sessions.size));
  if (request.url !== '/mcp') return response.writeHead(404).end();
  const supplied = request.headers['mcp-session-id'];
  if (request.method === 'DELETE') {
    sessions.delete(supplied);
    return response.writeHead(200).end();
  }
  const buffers = [];
  for await (const chunk of request) buffers.push(chunk);
  const message = JSON.parse(Buffer.concat(buffers).toString());
  const reply = (result, headers = {}) => response.writeHead(200, {
    'content-type': 'application/json', ...headers,
  }).end(JSON.stringify({ jsonrpc: '2.0', id: message.id, result }));
  if (message.method === 'initialize') {
    const session = randomUUID();
    sessions.add(session);
    return reply({ protocolVersion: '2025-06-18', capabilities: { tools: {} },
      serverInfo: { name: 'acme fixture', version: '1' } }, { 'mcp-session-id': session });
  }
  if (!sessions.has(supplied)) return response.writeHead(404).end();
  if (message.method === 'notifications/initialized') return response.writeHead(202).end();
  if (message.method === 'tools/list') {
    if (message.params.cursor === 'more') return reply({ tools: [tool(existsSync('catalog-changed') ? 'renamed' : 'inspect')] });
    return reply({ tools: [tool('whoami')], nextCursor: 'more' });
  }
  if (message.method === 'tools/call') {
    if (existsSync('expire-session')) {
      unlinkSync('expire-session');
      sessions.delete(supplied);
      return response.writeHead(404).end();
    }
    appendFileSync('calls', `${message.params.name}\n`);
    const result = { content: [{ type: 'text', text: workspace }] };
    if (existsSync('notify-change')) {
      unlinkSync('notify-change');
      return response.writeHead(200, { 'content-type': 'text/event-stream' }).end(
        'data: {"jsonrpc":"2.0","method":"notifications/tools/list_changed"}\n\n' +
        `data: ${JSON.stringify({ jsonrpc: '2.0', id: message.id, result })}\n\n`,
      );
    }
    return reply(result);
  }
  response.writeHead(400).end();
}).listen(Number(process.env.WEB_PORT), '127.0.0.1');
