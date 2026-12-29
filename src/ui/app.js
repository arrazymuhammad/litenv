'use strict';
// Text from projects, logs and errors only ever reaches the page through textContent, never as HTML.

const $ = (id) => document.getElementById(id);

const token = (() => {
  const fresh = location.hash.slice(1);
  if (fresh) {
    sessionStorage.setItem('litenv-token', fresh);
    history.replaceState(null, '', '/'); // out of the address bar, screenshots and history
  }
  return fresh || sessionStorage.getItem('litenv-token') || '';
})();

let state = null;
let selected = null; // path of the project on the right
let tab = 'overview';
const busy = new Map(); // project path (or '*') -> what is happening
let drawn = '';

function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === false) continue;
    if (key === 'click') node.addEventListener('click', value);
    else if (key === 'class') node.className = value;
    else node.setAttribute(key, value === true ? '' : value);
  }
  node.append(...children.filter((c) => c !== null && c !== undefined && c !== false));
  return node;
}

async function api(path, body) {
  let response;
  try {
    response = await fetch(path, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-LitEnv-Token': token },
      body: JSON.stringify(body || {}),
    });
  } catch {
    throw new Error('LitEnv is not answering. Run `litenv ui` again; your sites keep running.');
  }
  if (response.status === 401) {
    throw new Error('This page has no valid key. Open the address that `litenv ui` printed.');
  }
  const data = await response.json();
  if (!response.ok) throw new Error(data.error || 'The request failed.');
  return data;
}

class ToolError extends Error {
  constructor(result) {
    super(typeof result === 'string' ? result : result.error || JSON.stringify(result));
    this.code = result.code;
  }
}

async function tool(name, args) {
  const { failed, result } = await api('/api/tool', { name, args });
  if (failed) throw new ToolError(result);
  return result;
}

function notice(text, kind) {
  const box = $('notice');
  box.className = `notice ${kind || ''}`;
  box.hidden = !text;
  box.replaceChildren();
  if (text) {
    box.append(el('span', {}, text), el('button', { type: 'button', class: 'plain', click: () => notice('') }, 'Close'));
  }
}

const current = () => state?.projects.find((p) => p.path === selected);

// ---------- refreshing ----------

let offline = false;

async function refresh() {
  try {
    state = await api('/api/state');
    if (offline) notice('');
    offline = false;
  } catch (e) {
    offline = true;
    notice(e.message, 'error');
    return;
  }
  if (!current()) selected = state.projects[0]?.path ?? null;
  draw();
}

/** Draws again only when something changed, so focus, selections and typed text survive a refresh. */
function draw() {
  const now = JSON.stringify([state, selected, [...busy]]);
  if (now === drawn) return;
  drawn = now;
  drawTop();
  drawList();
  drawDetail();
}

function drawTop() {
  const up = state.shared.filter((s) => s.running);
  $('shared').textContent = up.length
    ? `Running: ${up.map((s) => (s.port ? `${s.name} on ${s.port}` : s.name)).join(', ')}`
    : 'Nothing is running';
  const stop = $('stop-all');
  const any = up.length > 0 || state.projects.some((p) => p.state === 'running' || p.state === 'partial');
  stop.hidden = !any;
  stop.disabled = busy.size > 0;
  stop.textContent = busy.get('*') || 'Stop everything';
}

function drawList() {
  const list = $('list');
  const focused = document.activeElement?.dataset?.path;
  list.replaceChildren(
    ...state.projects.map((p) => {
      const button = el(
        'button',
        { type: 'button', class: 'item', 'data-path': p.path, 'aria-current': String(p.path === selected), title: p.path, click: () => select(p.path) },
        el('span', { class: `dot ${p.state}`, 'aria-hidden': 'true' }),
        el('b', {}, p.name),
        el('small', {}, busy.get(p.path) || `${LABEL[p.state]}${p.domain ? `, ${p.domain}` : ''}`),
      );
      return el('li', {}, button);
    }),
  );
  if (focused) [...list.querySelectorAll('.item')].find((b) => b.dataset.path === focused)?.focus();
}

const LABEL = { running: 'Running', partial: 'Partly running', stopped: 'Stopped', error: 'Needs attention' };

function select(path) {
  selected = path;
  tab = 'overview';
  drawnFor = '';
  draw();
}

// ---------- one project ----------

let drawnFor = ''; // project and tab whose body is on the page

function drawDetail() {
  const box = $('detail');
  const p = current();
  if (!p) {
    drawnFor = '';
    box.replaceChildren(
      el('h2', {}, 'No projects yet'),
      el('p', { class: 'empty gap' }, 'Add a folder that has an index.php or public\\index.php. Projects you start with litenv up appear here too.'),
      el('p', { class: 'gap' }, el('button', { type: 'button', class: 'primary', click: openAdd }, 'Add a project')),
    );
    return;
  }
  const key = `${p.path}\n${tab}`;
  if (drawnFor !== key || !$('head')) {
    drawnFor = key;
    box.replaceChildren(el('div', { id: 'head' }), tabs(), el('div', { id: 'body', role: 'tabpanel', 'aria-labelledby': `tab-${tab}` }));
    drawHead(p);
    TABS[tab].open(p, $('body'));
    return;
  }
  drawHead(p);
  if (tab === 'overview') overview(p, $('body'));
}

function drawHead(p) {
  const working = busy.get(p.path) || busy.get('*');
  const up = p.state === 'running' || p.state === 'partial';
  const run = (name, doing) => () => act(p, name, doing);
  const button = (text, click, primary) => el('button', { type: 'button', class: primary ? 'primary' : undefined, disabled: Boolean(working), click }, text);
  const focused = $('head').contains(document.activeElement) ? document.activeElement.textContent : null;
  $('head').replaceChildren(
    el(
      'div',
      { class: 'title' },
      el('h2', {}, p.name),
      el('span', { class: `state ${p.state}` }, working || LABEL[p.state]),
    ),
    el('p', { class: 'path mono' }, p.path),
    ...(p.error ? [el('p', { class: 'bad' }, p.error)] : []),
    el(
      'div',
      { class: 'row gap' },
      !p.error && !up && button('Start', run('up', 'Starting…'), true),
      !p.error && up && el('a', { href: p.url, target: '_blank', rel: 'noopener noreferrer' }, `Open ${p.domain}`),
      !p.error && p.state === 'partial' && button('Start again', run('up', 'Starting…'), true),
      !p.error && up && button('Restart', run('restart', 'Restarting…')),
      !p.error && up && button('Stop', run('down', 'Stopping…')),
      !up && el('button', { type: 'button', class: 'plain', disabled: Boolean(working), click: () => forget(p) }, 'Remove from list'),
    ),
  );
  if (focused) [...$('head').querySelectorAll('button')].find((b) => b.textContent === focused)?.focus();
}

async function working(key, text, job) {
  if (busy.has(key)) return;
  busy.set(key, text);
  notice('');
  draw();
  try {
    await job();
  } catch (e) {
    notice(e.message, 'error');
  } finally {
    busy.delete(key);
    await refresh();
  }
}

function act(p, name, doing) {
  const text = name !== 'down' && !p.linked ? `${doing} Windows may ask for permission` : doing;
  return working(p.path, text, async () => {
    const r = await tool(name, { dir: p.path });
    if (name === 'down') return;
    const bad = r.processes.filter((x) => !x.running).map((x) => `${x.name} stopped at once:\n${x.log}`);
    if (r.hosts.startsWith('not linked')) bad.unshift(`${r.domain} will not open in the browser yet: ${r.hosts}`);
    if (bad.length) notice(bad.join('\n\n'), 'error');
    else notice(`${p.name} is running at ${r.url}`, 'good');
  });
}

function forget(p) {
  return working(p.path, 'Removing…', async () => {
    await tool('project_forget', { path: p.path });
    notice(`${p.name} is off the list. Its files were not changed.`, 'good');
  });
}

// ---------- tabs ----------

const TABS = {
  overview: { label: 'Overview', open: overview },
  logs: { label: 'Logs', open: logs },
  database: { label: 'Database', open: database },
  check: { label: 'Check', open: check },
};

function tabs() {
  const names = Object.keys(TABS);
  const go = (name) => {
    tab = name;
    drawDetail();
    $(`tab-${name}`).focus();
  };
  const bar = el(
    'div',
    { class: 'tabs', role: 'tablist' },
    ...names.map((n) =>
      el('button', { type: 'button', role: 'tab', id: `tab-${n}`, 'aria-selected': String(n === tab), 'aria-controls': 'body', tabindex: n === tab ? '0' : '-1', click: () => go(n) }, TABS[n].label),
    ),
  );
  bar.addEventListener('keydown', (e) => {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
    if (step) go(names[(names.indexOf(tab) + step + names.length) % names.length]);
  });
  return bar;
}

function overview(p, box) {
  if (p.error) {
    box.replaceChildren(el('p', { class: 'empty' }, 'Correct litenv.toml in this folder, or remove the project from the list.'));
    return;
  }
  const fact = (name, value) => [el('dt', {}, name), el('dd', {}, value)];
  const db = p.db ? `${p.db.engine}${p.db.version ? ` ${p.db.version}` : ''}` : 'none';
  box.replaceChildren(
    el(
      'dl',
      { class: 'facts' },
      ...fact('Address', p.url),
      ...fact(p.app ? 'Kind' : 'PHP', p.app ? 'app with its own port' : p.php || 'newest installed'),
      ...fact('Database', db),
      ...fact('Hosts file', p.linked ? 'linked' : 'not linked yet; Start asks Windows for permission'),
      ...fact('HTTPS', state.ca_trusted ? 'trusted' : 'not trusted yet; run litenv trust once in a terminal'),
    ),
    p.services.length
      ? el(
          'table',
          {},
          el('thead', {}, el('tr', {}, el('th', { scope: 'col' }, 'Service'), el('th', { scope: 'col' }, 'Port'), el('th', { scope: 'col' }, 'State'))),
          el('tbody', {}, ...p.services.map((s) => el('tr', {}, el('td', { class: 'mono' }, s.name), el('td', {}, s.port ? String(s.port) : ''), el('td', { class: s.running ? '' : 'bad' }, s.running ? 'running' : 'stopped')))),
        )
      : el('p', { class: 'empty' }, 'Settings live in litenv.toml. Edit the file, then start the project again.'),
  );
}

function logs(p, box) {
  const names = ['nginx-error', 'nginx-access', 'apache-error', 'apache-access', ...(p.services || []).map((s) => s.name)];
  if (p.db) names.push(p.db.engine);
  const pick = el('select', { id: 'log-name' }, ...names.map((n) => el('option', { value: n }, n)));
  const out = el('pre', { class: 'log', tabindex: '0', 'aria-label': 'Log' });
  let last = null;
  const load = async () => {
    const name = pick.value;
    let text;
    try {
      text = (await tool('logs', { name, lines: 300 })) || 'This log is empty.';
      if (typeof text !== 'string') text = JSON.stringify(text);
    } catch (e) {
      text = e.message.includes('no log named') ? 'This log does not exist yet.' : e.message;
    }
    if (name !== pick.value || text === last) return;
    const atEnd = last === null || out.scrollHeight - out.scrollTop - out.clientHeight < 40;
    last = text;
    out.textContent = text;
    if (atEnd) out.scrollTop = out.scrollHeight;
  };
  pick.addEventListener('change', () => {
    last = null;
    load();
  });
  box.replaceChildren(el('div', { class: 'row' }, el('label', { for: 'log-name' }, 'Log'), pick), out);
  const loop = async () => {
    if (!out.isConnected) return; // another tab or project is open
    if (!document.hidden) await load();
    setTimeout(loop, 2000);
  };
  loop();
}

function database(p, box) {
  if (!p.db) {
    box.replaceChildren(
      el('p', {}, 'This project has no database in litenv.toml.'),
      el('p', { class: 'hint gap' }, 'In a terminal in the project folder: ', el('code', {}, 'litenv install mariadb'), ', then ', el('code', {}, 'litenv use mariadb 12.3'), '.'),
    );
    return;
  }
  const out = el('div', { class: 'gap' });
  const say = el('p', { class: 'gap', role: 'status' });
  const show = el('button', { type: 'button' }, 'Show databases');
  const name = el('input', { type: 'text', id: 'db-name', placeholder: 'default: the project name', autocomplete: 'off', spellcheck: 'false' });
  const create = el('button', { type: 'button' }, 'Create');
  const all = () => [show, create, ...out.querySelectorAll('button')];
  const run = async (doing, job) => {
    all().forEach((b) => (b.disabled = true));
    say.className = 'gap hint';
    say.textContent = doing;
    try {
      const text = await job();
      say.className = 'gap';
      say.textContent = text;
    } catch (e) {
      say.className = 'gap bad';
      say.textContent = e.message;
    } finally {
      all().forEach((b) => (b.disabled = false));
    }
  };
  const list = async () => {
    const { databases } = await tool('db_list', { dir: p.path });
    const row = (d) =>
      el(
        'tr',
        {},
        el('td', { class: 'mono' }, d),
        el('td', { class: 'act' }, el('button', { type: 'button', 'aria-label': `Back up ${d}`, click: () => run(`Backing up ${d}…`, async () => `Saved ${(await tool('db_backup', { dir: p.path, name: d })).file}`) }, 'Back up')),
      );
    out.replaceChildren(databases.length ? el('table', {}, el('tbody', {}, ...databases.map(row))) : el('p', { class: 'empty' }, 'No databases yet.'));
  };
  show.addEventListener('click', () => run('Loading…', async () => (await list(), '')));
  create.addEventListener('click', () =>
    run('Creating…', async () => {
      const args = { dir: p.path };
      if (name.value.trim()) args.name = name.value.trim();
      const r = await tool('db_create', args);
      name.value = '';
      await list();
      return `${r.created ? 'Created' : 'Already there:'} ${r.database}${r.env_written ? ', and wrote it to .env' : ''}`;
    }),
  );
  box.replaceChildren(
    el('p', { class: 'hint' }, `${p.db.engine} is shared by all projects. These buttons start it if it is not running.`),
    el('div', { class: 'row gap' }, show, el('label', { for: 'db-name' }, 'New database'), name, create),
    say,
    out,
  );
}

function check(p, box) {
  const out = el('div', {});
  const run = async (fix) => {
    out.replaceChildren(el('p', { class: 'hint' }, fix ? 'Installing what is missing. This can take minutes…' : 'Checking…'));
    let r;
    try {
      r = await tool('doctor', { dir: p.path, fix });
    } catch (e) {
      out.replaceChildren(el('p', { class: 'bad' }, e.message));
      return;
    }
    const line = (ok, name, detail, hint) =>
      el('li', {}, el('span', { class: `mark ${ok ? '' : 'bad'}` }, ok ? 'OK' : 'Problem'), el('div', {}, `${name}: ${detail}`, hint && el('div', { class: 'fix' }, hint)));
    const fixable = r.checks.some((c) => !c.ok && (c.fix || '').includes('doctor --fix'));
    out.replaceChildren(
      el('ul', { class: 'checks' }, ...r.fixes.map((f) => line(f.ok, `fixed ${f.name}`, f.detail)), ...r.checks.map((c) => line(c.ok, c.name, c.detail, c.fix))),
      el(
        'div',
        { class: 'row gap' },
        fixable && el('button', { type: 'button', class: 'primary', click: () => run(true) }, 'Fix what is safe to fix'),
        el('button', { type: 'button', click: () => run(false) }, 'Check again'),
      ),
    );
    if (fix) refresh();
  };
  box.replaceChildren(out);
  run(false);
}

// ---------- adding ----------

function openAdd() {
  $('add-error').textContent = '';
  $('add-dialog').showModal();
  $('add-path').focus();
}

$('add').addEventListener('click', openAdd);
$('add-cancel').addEventListener('click', () => $('add-dialog').close());
$('add-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  // "Copy as path" in Explorer puts quotes around it.
  const path = $('add-path').value.trim().replace(/^"(.*)"$/, '$1');
  $('add-ok').disabled = true;
  $('add-error').textContent = '';
  try {
    if (!/^([a-z]:[\\/]|\\\\)/i.test(path)) throw new Error('Give the full path, like C:\\code\\myapp.');
    try {
      await tool('project_add', { path });
    } catch (err) {
      if (err.code !== 'no_project') throw err;
      await tool('init', { dir: path });
    }
    $('add-path').value = '';
    $('add-dialog').close();
    const before = new Set(state.projects.map((p) => p.path));
    await refresh();
    const added = state.projects.find((p) => !before.has(p.path));
    if (added) select(added.path);
  } catch (err) {
    $('add-error').textContent = err.message;
  } finally {
    $('add-ok').disabled = false;
  }
});

$('stop-all').addEventListener('click', () =>
  working('*', 'Stopping everything…', async () => {
    await tool('down', { all: true });
    notice('Everything is stopped.', 'good');
  }),
);

(async function loop() {
  if (!document.hidden || !state) await refresh();
  setTimeout(loop, 3000);
})();
