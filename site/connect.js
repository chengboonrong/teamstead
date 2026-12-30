// Shared by the public site and the start page of a Teamstead server.
(() => {
  const trigger = document.getElementById('connect');
  const guide = document.createElement('dialog');
  if (!trigger || !guide.showModal) return; // The link still opens the written guide.

  const copy = '<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="8" y="8" width="13" height="13" rx="3"/><path d="M15 5a2 2 0 0 0-2-2H6a3 3 0 0 0-3 3v7a2 2 0 0 0 2 2"/></svg>';
  const check = '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="m4 12 5 5L20 6"/></svg>';
  const arrow = '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M5 19 19 5M6 5h13v13"/></svg>';
  const docs = 'https://github.com/chengboonrong/teamstead/blob/main/deploy';

  guide.id = 'connect-guide';
  guide.setAttribute('aria-labelledby', 'connect-title');
  guide.setAttribute('closedby', 'any');
  guide.innerHTML = `
    <div class="guide-top">
      <h2 id="connect-title">Connect Teamstead</h2>
      <button type="button" class="close" aria-label="Close setup">
        <svg viewBox="0 0 24 24" aria-hidden="true"><path d="m6 6 12 12M6 18 18 6"/></svg>
      </button>
    </div>
    <div role="tablist" aria-label="Chat app">
      <button role="tab" id="chatgpt" aria-controls="connect-steps">ChatGPT</button>
      <button role="tab" id="claude" aria-controls="connect-steps">Claude</button>
    </div>
    <div id="connect-steps" role="tabpanel" tabindex="0">
      <ol class="workspace">
        <li>
          <div data-app="chatgpt">
            <h3>Install the Teamstead plugin</h3>
            <p>Open <b>Plugins</b> → <b>Your workspace</b>. Choose your company’s HR plugin and select <b>Install plugin</b> if prompted.</p>
          </div>
          <div data-app="claude">
            <h3>Find the Teamstead connector</h3>
            <p>Open <b>Customize</b> → <b>Connectors</b>. Find the HR connector your company added.</p>
          </div>
          <button class="custom">
            Set up a custom MCP server
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M9 5l7 7-7 7"/></svg>
          </button>
        </li>
        <li>
          <h3>Connect your work account</h3>
          <p>Select <b>Connect</b> and sign in with your work Google account. Check the app and permissions before you select <b>Allow</b>.</p>
        </li>
        <li>
          <h3>Try it in a chat</h3>
          <p data-app="chatgpt">Type <b>@</b> in a new chat and select Teamstead.</p>
          <p data-app="claude">In a new chat, enable Teamstead under <b>+</b> → <b>Connectors</b>.</p>
          <div class="copy-row">
            <span>Show my leave balance for this year.</span>
            <button aria-label="Copy question" title="Copy question">${copy}</button>
          </div>
        </li>
      </ol>
      <p class="help">Can’t find Teamstead? Ask your workspace owner for access.</p>
      <div class="setup" hidden>
        <button class="back">
          <svg viewBox="0 0 24 24" aria-hidden="true"><path d="M15 5l-7 7 7 7"/></svg>
          Back to workspace setup
        </button>
        <div class="address">
          <label for="teamstead-host">Your Teamstead address</label>
          <input id="teamstead-host" type="text" inputmode="url" autocomplete="off" autocapitalize="off" spellcheck="false"
            placeholder="https://hr.example.com" aria-describedby="host-note">
          <p id="host-note"><span>Enter the public HTTPS address of a Teamstead server you trust.</span> <a href="${docs}/free/README.md" target="_blank" rel="noreferrer">Set up a server</a></p>
        </div>
        <div class="endpoint">
          <b>MCP server URL</b>
          <div class="copy-row">
            <code></code>
            <button aria-label="Copy MCP server URL" title="Copy MCP server URL">${copy}</button>
          </div>
        </div>
        <ol data-app="chatgpt">
          <li>On ChatGPT web, choose <b>Plugins</b> → <b>+</b> → <b>Add custom MCP server</b>. Name it Teamstead, paste the URL and choose <b>OAuth</b>.</li>
          <li>Copy the <b>Callback URL</b> from <b>Advanced OAuth settings</b>. Have your server operator <a href="${docs}/README.md#connect-ai-clients" target="_blank" rel="noreferrer">register it</a> before continuing.</li>
          <li>Review the warning, choose <b>Create as a plugin</b> and sign in. Only workspace admins and owners can publish it for the team.</li>
        </ol>
        <ol data-app="claude">
          <li>In <b>Connectors</b>, choose <b>Add</b> → <b>Add custom connector</b>. For a team, an owner uses <a href="https://claude.ai/admin-settings/connectors" target="_blank" rel="noreferrer">Organization settings</a> → <b>Add</b> → <b>Custom</b> → <b>Web</b>.</li>
          <li>Paste the URL and select <b>Continue</b>. Choose <b>OAuth</b> → <b>Your own OAuth client</b>. Use the <a href="${docs}/README.md#connect-ai-clients" target="_blank" rel="noreferrer">registered client ID</a> and leave the secret blank.
            <div class="copy-row">
              <code>claude-connector</code>
              <button aria-label="Copy client ID" title="Copy client ID">${copy}</button>
            </div>
          </li>
          <li>Select <b>Add</b>, then <b>Connect</b> and sign in.</li>
        </ol>
      </div>
    </div>
    <div class="guide-bottom">
      <div aria-live="polite"></div>
      <a data-app="chatgpt" href="https://chatgpt.com/plugins" target="_blank" rel="noreferrer">Open ChatGPT Plugins ${arrow}</a>
      <a data-app="claude" href="https://claude.ai/customize/connectors" target="_blank" rel="noreferrer">Open Claude Connectors ${arrow}</a>
    </div>`;
  document.body.append(guide);
  const tabs = [...guide.querySelectorAll('[role=tab]')];
  const panel = guide.querySelector('[role=tabpanel]');
  const setup = guide.querySelector('.setup');
  const custom = guide.querySelector('.custom');
  const back = guide.querySelector('.back');
  const message = guide.querySelector('[aria-live]');
  let copied, timer;

  function clearNotice() {
    clearTimeout(timer);
    if (copied) copied.innerHTML = copy;
    copied = null;
    message.textContent = '';
  }

  function showSetup(show) {
    setup.hidden = !show;
    guide.querySelector('.workspace').hidden = show;
    guide.querySelector('.help').hidden = show;
    clearNotice();
    panel.scrollTop = 0;
  }
  custom.onclick = () => { showSetup(true); back.focus(); };
  back.onclick = () => { showSetup(false); custom.focus(); };

  function select(tab) {
    for (const button of tabs) {
      button.setAttribute('aria-selected', button === tab);
      button.tabIndex = button === tab ? 0 : -1;
    }
    panel.setAttribute('aria-labelledby', tab.id);
    for (const item of guide.querySelectorAll('[data-app]')) item.hidden = item.dataset.app !== tab.id;
    clearNotice();
    panel.scrollTop = 0;
  }
  for (const tab of tabs) {
    tab.onclick = () => select(tab);
    tab.onkeydown = event => {
      const other = tab === tabs[0] ? tabs[1] : tabs[0];
      const next = { ArrowLeft: other, ArrowRight: other, Home: tabs[0], End: tabs[1] }[event.key];
      if (next === undefined) return;
      event.preventDefault();
      select(next);
      next.focus();
    };
  }

  // The public site has no server of its own. Never infer one from the page URL
  // or pass an entered address to a third party.
  const host = guide.querySelector('input');
  const note = guide.querySelector('#host-note');
  const endpoint = guide.querySelector('.endpoint');
  function serverOrigin(value) {
    // //host would borrow the page's scheme, and the parser drops an empty ? or #.
    if (value.startsWith('/') || /[?#]/.test(value)) return '';
    let url;
    try {
      url = new URL(value.includes('://') ? value : 'https://' + value);
    } catch {
      return '';
    }
    if (url.protocol !== 'https:' || url.port || url.username || url.password ||
        url.search || url.hash || !/^\/(mcp\/employee\/?)?$/.test(url.pathname)) return '';
    // Reserved, private-use and example names (RFC 2606, RFC 6761, ICANN) never reach the apps.
    const name = url.hostname;
    const labels = name.split('.');
    if (name.length > 253 || labels.length < 2 ||
        !/^([a-z]{2,63}|xn--[a-z0-9-]{1,59})$/.test(labels.at(-1)) ||
        /^(localhost|localdomain|local|internal|intranet|private|lan|home|corp|mail|arpa|test|example|invalid|onion|alt)$/.test(labels.at(-1)) ||
        /(^|\.)example\.(com|net|org)$/.test(name) ||
        labels.some(part => !/^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$/.test(part))) return '';
    return url.origin;
  }
  function showEndpoint(origin) {
    endpoint.hidden = !origin;
    const code = endpoint.querySelector('code');
    code.textContent = origin;
    if (origin) code.append(document.createElement('wbr'), '/mcp/employee');
    clearNotice();
  }
  const configured = trigger.dataset.mcpUrl;
  const publicOrigin = configured && serverOrigin(configured);
  if (publicOrigin) {
    guide.querySelector('.address').hidden = true;
    showEndpoint(publicOrigin);
  } else {
    showEndpoint('');
    const hint = note.querySelector('span');
    if (configured) hint.textContent = 'Local servers need a public HTTPS address for these apps.';
    const original = hint.textContent;
    host.oninput = () => {
      const value = host.value.trim();
      const origin = serverOrigin(value);
      showEndpoint(origin);
      host.setAttribute('aria-invalid', !!value && !origin);
      note.hidden = !!origin;
      hint.textContent = value ? 'Enter a public HTTPS address like https://hr.example.com.' : original;
    };
  }

  for (const button of guide.querySelectorAll('.copy-row button')) {
    button.onclick = async () => {
      const text = button.previousElementSibling;
      clearNotice();
      try {
        await navigator.clipboard.writeText(text.textContent);
        copied = button;
        button.innerHTML = check;
        message.className = 'success';
        message.textContent = 'Copied to clipboard';
        timer = setTimeout(clearNotice, 2500);
      } catch {
        window.getSelection().selectAllChildren(text);
        message.className = '';
        message.textContent = 'Text selected. Use Copy on your device.';
      }
    };
  }
  const focusTab = () => tabs.find(tab => tab.tabIndex === 0).focus();
  function open() {
    guide.showModal();
    focusTab();
  }
  trigger.href = '#connect';
  trigger.setAttribute('aria-haspopup', 'dialog');
  trigger.setAttribute('role', 'button');
  trigger.onkeydown = event => {
    if (event.key === ' ') {
      event.preventDefault();
      open();
    }
  };
  trigger.onclick = event => {
    if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    open();
  };
  guide.querySelector('.close').onclick = () => guide.close();
  // A drag that ends outside the box also clicks the dialog itself; close only when it began there too.
  let pressedBackdrop = false;
  guide.onpointerdown = event => { pressedBackdrop = event.target === guide; };
  guide.onclick = event => { if (pressedBackdrop && event.target === guide) guide.close(); };
  guide.onclose = () => {
    if (guide.open) return;
    showSetup(false);
    trigger.focus({ preventScroll: true });
    // Drop the fragment so following #connect again opens the guide, without a new history entry.
    if (location.hash === '#connect') history.replaceState(history.state, '', location.pathname + location.search);
  };
  select(tabs[0]);
  window.addEventListener('hashchange', () => {
    if (location.hash === '#connect') open();
    else guide.close();
  });
  if (location.hash === '#connect') {
    open();
    // Chrome moves focus to the fragment target when loading ends. Put it back.
    addEventListener('load', () => setTimeout(() => {
      if (guide.open && !guide.contains(document.activeElement)) focusTab();
    }), { once: true });
  }
})();
