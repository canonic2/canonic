// A host proposes a real policy change and applies it on its own connection:
// only the connection that prepared a review can apply it, and its closing
// withdraws an unapplied one.
export const policyChange = { kind: 'rule_add', rule: { id: 'acme-host-approved', decision: 'allow',
  conditions: { domain: 'argv', executable: 'acme', arguments: { kind: 'exact', values: ['inspect'] } } } };

/** How a review ends for each answer to its form: Shield records a decline as
 * rejected, and a cancelled or unavailable form as withdrawn. */
export const reviewStatus = { accept: 'applied', decline: 'rejected', cancel: 'withdrawn', unavailable: 'withdrawn' };

/** The `data` of every JSON tool result in a Claude-format request body. */
export function returnedData(body) {
  const results = body.messages.flatMap(message => Array.isArray(message.content) ? message.content : [])
    .filter(block => block.type === 'tool_result');
  return results.flatMap(result => Array.isArray(result.content) ? result.content : [{ text: result.content }])
    .flatMap(block => {
      try { return [JSON.parse(block.text).data]; } catch { return []; }
    }).filter(Boolean);
}

function objectEnd(text, start, budget) {
  let depth = 0;
  let inString = false;
  for (let index = start; index < text.length; index++) {
    if (--budget.remaining < 0) return -1;
    const char = text[index];
    if (inString) {
      if (char === '\\') index++;
      else if (char === '"') inString = false;
    } else if (char === '"') {
      inString = true;
    } else if (char === '{') {
      depth++;
    } else if (char === '}' && --depth === 0) {
      return index + 1;
    }
  }
  return -1;
}

function findInText(text) {
  try { return find(JSON.parse(text)); } catch { /* wrapped text */ }
  // A JSON object starts with a quoted key or a closing brace. Search again
  // after an invalid candidate so stray braces in prose cannot hide a result,
  // while keeping total scanned characters linear in the segment length.
  const objectStart = /\{(?=\s*["}])/g;
  const budget = { remaining: Math.max(text.length * 4, 65_536) };
  let match;
  while ((match = objectStart.exec(text)) !== null && budget.remaining > 0) {
    const start = match.index;
    const end = objectEnd(text, start, budget);
    if (end === -1) continue;
    let candidate;
    try { candidate = JSON.parse(text.slice(start, end)); } catch { continue; }
    const found = find(candidate);
    if (found != null) return found;
    // The recursive search already visited the contents of this object.
    objectStart.lastIndex = end;
  }
  return undefined;
}

function find(value) {
  if (typeof value === 'string') {
    const blocks = [...value.matchAll(/<untrusted_context>([\s\S]*?)<\/untrusted_context>/g)];
    if (blocks.length) {
      for (const [, block] of blocks) {
        const found = findInText(block.trim());
        if (found != null) return found;
      }
    }
    return findInText(value);
  }
  if (value && typeof value === 'object') {
    const direct = value.apply_arguments;
    if (direct && typeof direct === 'object' && !Array.isArray(direct)) return direct;
    for (const item of Array.isArray(value) ? value : Object.values(value)) {
      const found = find(item);
      if (found != null) return found;
    }
  }
  return undefined;
}

/** The first `apply_arguments` in a host's conversation, whatever JSON text wraps it.
 * Pass the messages, not the whole request, whose tool schemas name the field. */
export function applyArguments(messages) {
  const found = find(messages);
  if (!found) throw new Error(`No proposal in ${JSON.stringify(messages)}`);
  return found;
}

const steps = (name, messages) => [
  { name: name('policy_propose'), input: { change: policyChange } },
  { name: name('policy_apply'), input: body => applyArguments(messages(body)) },
];

/** Scripted Claude steps that propose `policyChange`, then apply it with the returned arguments. */
export const policyChangeSteps = () => steps(tool => `mcp__shield__${tool}`, body => body.messages);

/** The same steps for the Gemini API peer, whose tool names carry a server prefix. */
export const geminiPolicyChangeSteps = () => steps(suffix => body => body.tools
  ?.flatMap(tool => tool.functionDeclarations ?? [])
  .find(tool => tool.name === suffix || tool.name?.endsWith(`_${suffix}`))?.name, body => body.contents);
