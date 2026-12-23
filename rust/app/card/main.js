// The page behind every chat card: a bridge to the chat app (MCP Apps, 2026-01-26)
// and the A2UI renderer. src/mcp/cards.rs decides what a card shows and what its
// buttons do. A button sends one of these events:
//   open_link {url}         open a page in the browser
//   show {view}             swap in a prepared part of the card, such as a question
//   load_card {screen, …}   draw another card; the rest are that tool's arguments
//   any other name          call that tool with the context as its arguments. Keys that
//                           start with "_" are for afterwards: the message to show
//                           (_say) and the card to draw (_screen and its arguments).
import {MessageProcessor, basicCatalog, setMarkdownRenderer} from '@a2ui/web_core/v1_0';
import {A2uiSurface} from '@a2ui/lit';
import {html, render} from 'lit';
void A2uiSurface; // the import registers <a2ui-surface>

const root = document.getElementById('app');
const status = document.getElementById('status');

// Headings, bold and backslash escapes. Everything else stays text, so nothing that
// a person typed can become markup.
const literal = c => `&#${c.charCodeAt(0)};`;
setMarkdownRenderer(async text =>
  text
    .replace(/\\([!-/:-@[-`{-~])/g, (_, c) => literal(c))
    .replace(/&(?!#\d+;)|[<>"']/g, literal)
    .split('\n')
    .map(line => {
      const [, marks, rest] = /^(#{1,3}) (.*)$/.exec(line) ?? [, '', line];
      const tag = marks ? `h${marks.length + 1}` : 'p';
      return `<${tag}>${rest.replace(/\*\*(.+?)\*\*/g, '<strong>$1</strong>')}</${tag}>`;
    })
    .join(''),
);

let sent = 0;
const waiting = new Map();
const post = message => parent.postMessage({jsonrpc: '2.0', ...message}, '*');
const notify = (method, params = {}) => post({method, params});
// ponytail: no time limit, because a chat app may be asking the person first. If it never
// answers, the card keeps waiting until the chat is opened again.
const request = (method, params) =>
  new Promise((resolve, reject) => {
    waiting.set(++sent, {resolve, reject});
    post({id: sent, method, params});
  });

const wait = ms => new Promise(resolve => setTimeout(resolve, ms));

// A chat app shows the whole card at once, and its top can be out of sight. So a message
// about a button goes below that button's row. News about the next card goes above it.
let pressed;
function say(text = '', kind = '') {
  if (text === status.textContent) return;
  const row = kind !== 'done' && text && pressed?.closest('a2ui-basic-row');
  row ? row.after(status) : root.before(status);
  status.role = kind === 'error' ? 'alert' : 'status';
  status.dataset.kind = kind;
  status.textContent = text;
  if (text && kind === 'done') status.focus();
}

async function call(name, args) {
  // ChatGPT turns a refusal into an error of its own, with Teamstead's words inside:
  // … [TextContent(type='text', text='400: Choose the first day.', annotations=None, …
  const result = await request('tools/call', {name, arguments: args}).catch(error => ({
    isError: true,
    content: [{text: error?.message?.replace(/\\(?=[\\'"])/g, '')}],
  }));
  const text = result?.content?.[0]?.text ?? '';
  if (result?.isError) {
    // Teamstead's own refusal starts with an HTTP status and calls a field start_date. A
    // person needs neither. Any other error is the chat app's, and means nothing to them.
    const [, whole, , quoted] = /^\d{3}: (.+)|\btext=(['"])\d{3}: (.+?)\2, annotations=/s.exec(text) ?? [];
    throw {reason: (whole ?? quoted)?.replace(/([a-z])_(?=[a-z])/gi, '$1 ')};
  }
  return {text, data: result.structuredContent ?? JSON.parse(text)};
}

let views = [];
async function load({screen, ...args}, pauses = [1000, 2000, 4000]) {
  try {
    const {data} = await call('load_card', {screen, arguments: args});
    views = data.views;
    processor.processMessages(data.messages);
  } catch (error) {
    // The chat app passes the call on, and loses one now and then. Drawing a card changes
    // nothing, so it can ask again. A change never does that by itself.
    const [pause, ...rest] = pauses;
    if (error?.reason || !pause) throw error;
    await wait(pause);
    await load({screen, ...args}, rest);
  }
}

const told = [];
async function press(name, context) {
  say();
  if (name === 'open_link') {
    // A chat app can refuse a link without an error.
    if ((await request('ui/open-link', {url: context.url}))?.isError) throw {};
    return;
  }
  if (name === 'show') return show(views[context.view]);
  if (name === 'load_card') return load(context);
  const entries = Object.entries(context);
  const {say: done, ...next} = Object.fromEntries(
    entries.filter(([key]) => key[0] === '_').map(([key, value]) => [key.slice(1), value]),
  );
  const button = pressed.ariaLabel ?? pressed.innerText;
  // The model did not make this call, so it is told about it with the next message. Each
  // update replaces the one before, so it repeats the earlier presses.
  const tell = answer => {
    told.push(`The user pressed "${button}" on the card, which called ${name}. ${answer}`);
    request('ui/update-model-context', {content: [{type: 'text', text: told.join('\n')}]}).catch(() => {});
  };
  try {
    const {text} = await call(name, Object.fromEntries(entries.filter(([key]) => key[0] !== '_')));
    tell(`Result: ${text}`);
  } catch (error) {
    tell(error?.reason ? `Teamstead refused: ${error.reason}` : 'No answer came back, so it may or may not be done.');
    throw error;
  }
  say(done, 'done');
  // The change is made. If the next card cannot be drawn, the used buttons must still go.
  await load(next).catch(() => render('', root));
  return done;
}

async function show(part) {
  const before = new Set(root.querySelectorAll('input, button'));
  processor.processMessages([{version: '1.0', updateComponents: {surfaceId: 'card', components: [part]}}]);
  await wait(60);
  // Go to the text field, or to the button that changes nothing, which comes last.
  const fresh = [...root.querySelectorAll('input, button')].filter(e => !before.has(e));
  (fresh.find(e => e.matches('input')) ?? fresh.at(-1))?.focus();
}

let busy = false;
root.addEventListener(
  'click',
  event => {
    const button = event.target.closest('button');
    // A question can appear under the pointer. A double click must not answer it.
    if (button && event.detail > 1) return event.stopPropagation();
    if (!busy) pressed = button;
  },
  true,
);
async function run(task, failure) {
  if (busy) return;
  busy = true;
  document.body.setAttribute('aria-busy', 'true');
  const slow = setTimeout(() => status.textContent || say('One moment…'), 800);
  try {
    say(await task(), 'done');
  } catch (error) {
    say(error?.reason ?? failure, 'error');
  }
  clearTimeout(slow);
  document.body.removeAttribute('aria-busy');
  busy = false;
}

const processor = new MessageProcessor([basicCatalog], ({name, context}) =>
  run(() => press(name, context ?? {}), 'That did not work. Please try again.'),
);
processor.onSurfaceCreated(surface => render(html`<a2ui-surface .surface=${surface}></a2ui-surface>`, root));

function theme({theme, styles} = {}) {
  const {classList, style} = document.documentElement;
  if (theme) {
    classList.toggle('a2ui-dark', theme === 'dark');
    classList.toggle('a2ui-light', theme === 'light');
  }
  for (const [name, value] of Object.entries(styles?.variables ?? {})) {
    if (name.startsWith('--') && value) style.setProperty(name, value);
  }
}

let input = {};
addEventListener('message', ({source, data}) => {
  if (source !== parent || data?.jsonrpc !== '2.0') return;
  const {id, method, params, result, error} = data;
  if (!method) {
    const reply = waiting.get(id);
    waiting.delete(id);
    return error ? reply?.reject(error) : reply?.resolve(result);
  }
  if (method === 'ui/notifications/tool-input') input = params?.arguments ?? {};
  if (method === 'ui/notifications/host-context-changed') theme(params);
  if (method === 'ui/notifications/tool-result') {
    // The card asks for its own content: a card in an old chat then shows today's state,
    // and the model's answer stays as it was. The model explains a refusal itself.
    if (params?.isError) return say();
    run(() => load({screen: document.body.dataset.screen, ...input}), 'This card could not be loaded.');
  }
  if (id !== undefined) post({id, result: {}}); // ping and ui/resource-teardown
});

const {hostContext} = await request('ui/initialize', {
  protocolVersion: '2026-01-26',
  appInfo: {name: 'teamstead', version: '1'},
  appCapabilities: {availableDisplayModes: ['inline']},
});
theme(hostContext);
document.body.hidden = false; // not sooner, or a dark chat gets a white flash
notify('ui/notifications/initialized');
new ResizeObserver(() => {
  const {width, height} = document.documentElement.getBoundingClientRect();
  notify('ui/notifications/size-changed', {width: Math.ceil(width), height: Math.ceil(height)});
}).observe(document.documentElement);
