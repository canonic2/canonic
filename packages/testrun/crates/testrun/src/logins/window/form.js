() => {
  // A person can see and reach the element. Sites hide fields that only a
  // program would fill in.
  const usable = (element) => {
    const box = element.getBoundingClientRect();
    return (
      box.width > 0 &&
      box.height > 0 &&
      box.right + scrollX > 0 &&
      box.bottom + scrollY > 0 &&
      element.checkVisibility({ opacityProperty: true, visibilityProperty: true }) &&
      !element.closest('[aria-hidden="true"]')
    );
  };
  const only = (selector) => {
    try {
      return document.querySelectorAll(selector).length === 1;
    } catch {
      return false;
    }
  };
  // Some frameworks number their IDs and names anew on every load.
  const generated = { id: /[\d:]/, name: /\d{4}/ };
  // A selector that should still match after the page loads again. One for the
  // password matches nothing else, so it's never typed into a readable field.
  const selector = (element) => {
    const kind = element.type === 'password' ? '[type="password"]' : '';
    for (const name of ['name', 'autocomplete', 'id', 'type']) {
      const value = element.getAttribute(name);
      if (!value || value.includes('>>') || generated[name]?.test(value)) continue;
      const found = `${element.localName}${kind}[${name}=${JSON.stringify(value)}]`;
      if (only(found)) return found;
    }
    const path = [];
    for (let at = element; at.parentElement; at = at.parentElement) {
      const alike = [...at.parentElement.children].filter((other) => other.localName === at.localName);
      path.unshift(`${at.localName}:nth-of-type(${alike.indexOf(at) + 1})`);
    }
    return path.join(' > ') + kind;
  };

  const form = () => {
    const inputs = [...document.querySelectorAll('input')].filter((input) => usable(input) && !input.disabled);
    const passwords = inputs.filter((input) => input.type === 'password');
    // Two password fields belong to a page that creates or changes a login.
    if (passwords.length !== 1) return null;
    const [password] = passwords;
    // Without a form, this leaves out the fields and buttons of other forms.
    const within = (element) => element.form === password.form;
    const before = (element) =>
      Boolean(password.compareDocumentPosition(element) & Node.DOCUMENT_POSITION_PRECEDING);
    const names = inputs.filter(
      (input) => ['text', 'email', 'tel'].includes(input.type) && within(input) && before(input),
    );
    const username =
      names.find((input) => /\b(username|email)\b/.test(input.autocomplete)) ??
      names.find((input) => input.type === 'email') ??
      names.at(-1);
    // A button can stay disabled until the fields are filled in.
    const buttons = [...document.querySelectorAll('button, input[type="submit"], input[type="image"]')].filter(
      (button) => usable(button) && within(button) && !before(button) && button.type !== 'reset',
    );
    const submit =
      buttons.find((button) => ['submit', 'image'].includes(button.getAttribute('type')?.toLowerCase())) ??
      buttons.find((button) => button.type !== 'button') ??
      // A button with only an icon usually shows the password.
      buttons.find((button) => button.innerText.trim());
    if (!submit) return null;
    return {
      username: username ? selector(username) : null,
      password: selector(password),
      submit: selector(submit),
    };
  };
  const found = form();
  return JSON.stringify({
    form: found,
    origin: location.origin,
    path: location.pathname,
    text: found ? document.body.innerText.slice(0, 20000) : '',
  });
}
