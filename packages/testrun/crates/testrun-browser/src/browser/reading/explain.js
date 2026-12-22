// Explains why a locator did not give one usable element. Names are untrusted page content.
async (injected, options, elements, blocked) => {
  const limit = 5;
  const field = 'input,select,textarea,[contenteditable],[role=textbox],[role=searchbox],[role=combobox],[role=listbox],[role=slider],[role=spinbutton],[role=progressbar],[role=scrollbar],[role=meter]';
  // These pull in the name of an element outside the subtree being checked.
  const reference = '[aria-labelledby],[aria-owns]';
  const find = (selector, root = document) => injected.querySelectorAll(injected.parseSelector(selector), root);
  const trim = value => Array.from(injected.utils.normalizeWhiteSpace(String(value ?? ''))).slice(0, 80).join('');
  // The text of a node without the contents of any field in it.
  const textOf = node => node.nodeType === 3 ? node.data
    : node.nodeType !== 1 || node.matches(field) || node.isContentEditable || ['SCRIPT', 'STYLE'].includes(node.nodeName) ? ''
      : Array.from(node.childNodes, textOf).join(' ');
  // An accessible name can include the value of another field it draws on.
  // Such a name is rebuilt from the text outside the fields.
  const nameOf = element => {
    if (element.isContentEditable) return '';
    if (element.nodeName === 'LABEL') return trim(textOf(element));
    const ids = (element.getAttribute('aria-labelledby') || '').split(/\s+/).filter(Boolean);
    const labels = ids.length ? ids.map(id => element.getRootNode().getElementById?.(id)).filter(Boolean) : Array.from(element.labels || []);
    const drawsOnField = element.matches('[aria-owns]') || [element, ...labels].some(source =>
      [source, ...find(`css=${field},${reference}`, source)].some(node => node !== element && node.matches(`${field},${reference}`)));
    const name = drawsOnField ? element.getAttribute('aria-label') || labels.map(textOf).join(' ')
      : injected.utils.getElementAccessibleNameText(element, true);
    return trim(name || textOf(element));
  };
  const describe = element => ({
    tag:element.nodeName.toLowerCase(), role:injected.utils.getAriaRole(element), name:nameOf(element),
    visible:injected.utils.isElementVisible(element),
    ...(element.nodeName === 'LABEL' ? {hasControl:!!element.control} : {}),
  });

  const result = {matchCount:elements.length};
  if (options.scope) result.scopeMatchCount = find(options.scope).length;
  if (elements.length > 1) {
    result.matches = elements.slice(0, limit).map(describe);
    result.hint = 'Narrow the locator to one of matches with exact, within, visible, nth or a test ID.';
    return result;
  }
  if (elements.length === 1) {
    // Stability needs animation frames, which a page that isn't drawn never gets.
    const undrawn = new Promise(resolve => injected.utils.builtins.setTimeout(() => resolve({waitingFor:'stable'}), 500));
    const state = options.action ? await Promise.race([blocked(elements[0], options.action), undrawn]) : null;
    if (state) {
      result.waitingFor = state.waitingFor;
      if (state.coveredBy) result.coveredBy = describe(state.coveredBy);
    }
    return result;
  }
  if (result.scopeMatchCount === 0) {
    result.hint = 'The within parent matched no element. Check the parent locator and frame.';
    return result;
  }
  const wanted = trim(options.wanted).toLowerCase();
  const words = wanted.split(' ').filter(Boolean);
  const distance = ({name}) => {
    const text = name.toLowerCase();
    return text.includes(wanted) ? 0 : words.some(word => text.includes(word)) ? 1 : 2;
  };
  const candidates = options.nearby ? find(options.nearby).slice(0, 256).map(describe) : [];
  candidates.sort((left, right) => distance(left) - distance(right));
  result.candidates = candidates.slice(0, limit);
  const [closest] = result.candidates;
  result.hint = !closest ? 'No element matched the locator. Check the locator and frame.'
    : closest.hasControl === false && distance(closest) === 0
      ? 'The closest label has no associated control. Locate the field by role, placeholder, test ID or CSS.'
      : 'No element matched. Compare the locator with candidates; exact requires the whole name.';
  return result;
}
