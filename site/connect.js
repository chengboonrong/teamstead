// Shared by the public site and the start page of a Teamstead server.
(() => {
  const trigger = document.getElementById('connect');
  const guide = document.createElement('dialog');
  if (!trigger || !guide.showModal) return; // The link still opens the written guide.

  // OpenAI and Claude marks from Simple Icons 13.21.0 (CC0).
  const chatgpt = '<svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path d="M22.2819 9.8211a5.9847 5.9847 0 0 0-.5157-4.9108 6.0462 6.0462 0 0 0-6.5098-2.9A6.0651 6.0651 0 0 0 4.9807 4.1818a5.9847 5.9847 0 0 0-3.9977 2.9 6.0462 6.0462 0 0 0 .7427 7.0966 5.98 5.98 0 0 0 .511 4.9107 6.051 6.051 0 0 0 6.5146 2.9001A5.9847 5.9847 0 0 0 13.2599 24a6.0557 6.0557 0 0 0 5.7718-4.2058 5.9894 5.9894 0 0 0 3.9977-2.9001 6.0557 6.0557 0 0 0-.7475-7.0729zm-9.022 12.6081a4.4755 4.4755 0 0 1-2.8764-1.0408l.1419-.0804 4.7783-2.7582a.7948.7948 0 0 0 .3927-.6813v-6.7369l2.02 1.1686a.071.071 0 0 1 .038.052v5.5826a4.504 4.504 0 0 1-4.4945 4.4944zm-9.6607-4.1254a4.4708 4.4708 0 0 1-.5346-3.0137l.142.0852 4.783 2.7582a.7712.7712 0 0 0 .7806 0l5.8428-3.3685v2.3324a.0804.0804 0 0 1-.0332.0615L9.74 19.9502a4.4992 4.4992 0 0 1-6.1408-1.6464zM2.3408 7.8956a4.485 4.485 0 0 1 2.3655-1.9728V11.6a.7664.7664 0 0 0 .3879.6765l5.8144 3.3543-2.0201 1.1685a.0757.0757 0 0 1-.071 0l-4.8303-2.7865A4.504 4.504 0 0 1 2.3408 7.872zm16.5963 3.8558L13.1038 8.364 15.1192 7.2a.0757.0757 0 0 1 .071 0l4.8303 2.7913a4.4944 4.4944 0 0 1-.6765 8.1042v-5.6772a.79.79 0 0 0-.407-.667zm2.0107-3.0231l-.142-.0852-4.7735-2.7818a.7759.7759 0 0 0-.7854 0L9.409 9.2297V6.8974a.0662.0662 0 0 1 .0284-.0615l4.8303-2.7866a4.4992 4.4992 0 0 1 6.6802 4.66zM8.3065 12.863l-2.02-1.1638a.0804.0804 0 0 1-.038-.0567V6.0742a4.4992 4.4992 0 0 1 7.3757-3.4537l-.142.0805L8.704 5.459a.7948.7948 0 0 0-.3927.6813zm1.0976-2.3654l2.602-1.4998 2.6069 1.4998v2.9994l-2.5974 1.4997-2.6067-1.4997Z"/></svg>';
  const claude = '<svg viewBox="0 0 24 24" fill="#e88964" aria-hidden="true"><path d="m4.7144 15.9555 4.7174-2.6471.079-.2307-.079-.1275h-.2307l-.7893-.0486-2.6956-.0729-2.3375-.0971-2.2646-.1214-.5707-.1215-.5343-.7042.0546-.3522.4797-.3218.686.0608 1.5179.1032 2.2767.1578 1.6514.0972 2.4468.255h.3886l.0546-.1579-.1336-.0971-.1032-.0972L6.973 9.8356l-2.55-1.6879-1.3356-.9714-.7225-.4918-.3643-.4614-.1578-1.0078.6557-.7225.8803.0607.2246.0607.8925.686 1.9064 1.4754 2.4893 1.8336.3643.3035.1457-.1032.0182-.0728-.164-.2733-1.3539-2.4467-1.445-2.4893-.6435-1.032-.17-.6194c-.0607-.255-.1032-.4674-.1032-.7285L6.287.1335 6.6997 0l.9957.1336.419.3642.6192 1.4147 1.0018 2.2282 1.5543 3.0296.4553.8985.2429.8318.091.255h.1579v-.1457l.1275-1.706.2368-2.0947.2307-2.6957.0789-.7589.3764-.9107.7468-.4918.5828.2793.4797.686-.0668.4433-.2853 1.8517-.5586 2.9021-.3643 1.9429h.2125l.2429-.2429.9835-1.3053 1.6514-2.0643.7286-.8196.85-.9046.5464-.4311h1.0321l.759 1.1293-.34 1.1657-1.0625 1.3478-.8804 1.1414-1.2628 1.7-.7893 1.36.0729.1093.1882-.0183 2.8535-.607 1.5421-.2794 1.8396-.3157.8318.3886.091.3946-.3278.8075-1.967.4857-2.3072.4614-3.4364.8136-.0425.0304.0486.0607 1.5482.1457.6618.0364h1.621l3.0175.2247.7892.522.4736.6376-.079.4857-1.2142.6193-1.6393-.3886-3.825-.9107-1.3113-.3279h-.1822v.1093l1.0929 1.0686 2.0035 1.8092 2.5075 2.3314.1275.5768-.3218.4554-.34-.0486-2.2039-1.6575-.85-.7468-1.9246-1.621h-.1275v.17l.4432.6496 2.3436 3.5214.1214 1.0807-.17.3521-.6071.2125-.6679-.1214-1.3721-1.9246L14.38 17.959l-1.1414-1.9428-.1397.079-.674 7.2552-.3156.3703-.7286.2793-.6071-.4614-.3218-.7468.3218-1.4753.3886-1.9246.3157-1.53.2853-1.9004.17-.6314-.0121-.0425-.1397.0182-1.4328 1.9672-2.1796 2.9446-1.7243 1.8456-.4128.164-.7164-.3704.0667-.6618.4008-.5889 2.386-3.0357 1.4389-1.882.929-1.0868-.0062-.1579h-.0546l-6.3385 4.1164-1.1293.1457-.4857-.4554.0608-.7467.2307-.2429 1.9064-1.3114Z"/></svg>';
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
      <button role="tab" id="chatgpt" aria-controls="connect-steps">${chatgpt} ChatGPT</button>
      <button role="tab" id="claude" aria-controls="connect-steps">${claude} Claude</button>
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
      <a data-app="chatgpt" href="https://chatgpt.com/plugins" target="_blank" rel="noreferrer">${chatgpt} Open ChatGPT Plugins ${arrow}</a>
      <a data-app="claude" href="https://claude.ai/customize/connectors" target="_blank" rel="noreferrer">${claude} Open Claude Connectors ${arrow}</a>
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
