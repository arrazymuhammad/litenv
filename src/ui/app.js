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
let tab = 'file';
const files = new Map(); // project path -> the text of its litenv.toml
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
  // A project with a problem first, else a running one.
  if (!current()) selected = (state.projects.find((p) => p.state === 'partial' || p.state === 'error') || state.projects.find(isUp) || state.projects[0])?.path ?? null;
  await readFile();
  draw();
}

/** The file can change under us, so it is read again with every refresh. */
async function readFile() {
  const p = current();
  if (!p || p.error) return;
  try {
    files.set(p.path, (await api('/api/file', { path: p.path })).text);
  } catch (e) {
    files.set(p.path, `# ${e.message}`);
  }
}

/** Draws again only when something changed, so focus, selections and typed text survive a refresh. */
function draw() {
  const now = JSON.stringify([state, selected, files.get(selected), [...busy]]);
  if (now === drawn) return;
  drawn = now;
  const focused = document.activeElement?.dataset?.key;
  drawTop();
  drawList();
  drawPage();
  if (focused) [...document.querySelectorAll('[data-key]')].find((n) => n.dataset.key === focused)?.focus();
}

// ---------- header ----------

function drawTop() {
  $('version').textContent = state.version;
  // The watcher is LitEnv's own helper, not something a project asked for.
  const shared = state.shared.filter((s) => s.name !== 'watcher');
  $('shared').replaceChildren(
    ...(shared.length
      ? shared.map((s) => el('li', { class: s.running ? undefined : 'idle' }, s.port ? `${s.name} ${s.port}` : s.name))
      : [el('li', { class: 'idle' }, 'nothing is running')]),
  );
  const stop = $('stop-all');
  stop.hidden = !shared.some((s) => s.running) && !state.projects.some((p) => isUp(p));
  stop.disabled = busy.size > 0;
  stop.textContent = busy.get('*') || 'Stop all';
}

// ---------- the list ----------

const isUp = (p) => p.state === 'running' || p.state === 'partial';
const ORDER = { running: 0, partial: 1, error: 2, stopped: 3 };
const ENGINES = { mariadb: 'MariaDB', mysql: 'MySQL', postgres: 'PostgreSQL' };

function stackOf(p) {
  if (p.error) return '';
  const port = p.app && p.services.find((s) => s.name === `app-${p.domain}`)?.port;
  const what = p.app ? `App${port ? ` on :${port}` : ''}` : `PHP ${p.php || '(newest)'}`;
  const db = p.db && `${ENGINES[p.db.engine] || p.db.engine}${p.db.version ? ` ${p.db.version}` : ''}`;
  return [what, db].filter(Boolean).join(' · ');
}

const stoppedParts = (p) => (p.services || []).filter((s) => !s.running).map((s) => s.name);

function noteOf(p) {
  const working = busy.get(p.path) || busy.get('*');
  if (working) return [working, false];
  if (p.error) return [p.error, true];
  if (p.state === 'partial') {
    const dead = stoppedParts(p);
    return [dead.length ? `stopped: ${dead.join(', ')}` : 'the web server is not running', true];
  }
  return ['', false];
}

function row(p) {
  const up = isUp(p);
  const working = Boolean(busy.get(p.path) || busy.get('*'));
  const [note, bad] = noteOf(p);
  const flip = () => (up ? act(p, 'down', 'Stopping…') : act(p, 'up', 'Starting…'));
  return el(
    'li',
    { class: `project ${p.state}${p.path === selected ? ' open' : ''}` },
    el('button', { type: 'button', role: 'switch', class: 'switch', 'data-key': `switch ${p.path}`, 'aria-checked': String(up), 'aria-label': `Run ${p.name}`, disabled: working || Boolean(p.error), click: flip }),
    el(
      'button',
      { type: 'button', class: 'who', 'data-key': `who ${p.path}`, 'aria-current': String(p.path === selected), title: note || p.path, click: () => select(p.path) },
      el('b', {}, p.name),
      el('span', { class: bad ? 'bad' : undefined }, note || p.domain || p.path),
    ),
  );
}

function drawList() {
  // Running first; within a group the server already sorted by name.
  $('list').replaceChildren(...[...state.projects].sort((a, b) => ORDER[a.state] - ORDER[b.state]).map(row));
}

async function select(path) {
  if (selected === path) return;
  selected = path;
  tab = 'file';
  drawnFor = '';
  await readFile();
  draw();
}

// ---------- one project ----------

let drawnFor = ''; // project and tab whose body is on the page

function drawPage() {
  const box = $('page');
  const p = current();
  if (!p) {
    drawnFor = '';
    box.replaceChildren(
      el('h2', {}, 'No projects yet'),
      el('p', { class: 'lead' }, 'Add a folder that has an index.php or public\\index.php. Projects you start with litenv up appear here too.'),
      el('p', {}, el('button', { type: 'button', class: 'primary', click: openAdd }, 'Add a folder')),
    );
    return;
  }
  const key = `${p.path}\n${p.error ? 'error' : tab}`;
  if (drawnFor !== key || !$('head')) {
    drawnFor = key;
    const body = el('div', { id: 'body', role: 'tabpanel' });
    box.replaceChildren(el('div', { id: 'head' }), p.error ? '' : tabs(), body);
    drawHead(p);
    if (p.error) body.replaceChildren(el('p', { class: 'bad' }, p.error), el('p', { class: 'hint gap' }, 'Correct litenv.toml in this folder, or remove the project from the list.'));
    else TABS[tab].open(p, body);
    return;
  }
  drawHead(p);
  if (!p.error && tab === 'file') file(p, $('body'));
}

/** What the same thing looks like in a terminal, in the project's folder. */
function command(p) {
  if (tab === 'database') return 'litenv db list';
  if (tab === 'check') return 'litenv doctor';
  if (p.state === 'partial') return 'litenv restart';
  return p.state === 'running' ? 'litenv down' : 'litenv up';
}

function sentence(p) {
  if (p.error) return ['cannot be read.'];
  const link = el('a', { href: p.url, target: '_blank', rel: 'noopener noreferrer' }, p.domain);
  const port = p.app && p.services.find((s) => s.name === `app-${p.domain}`)?.port;
  const what = p.app ? `running your app${port ? ` from port ${port}` : ''}` : `on PHP ${p.php || '(newest)'}`;
  const on = p.db ? `${what} with ${ENGINES[p.db.engine] || p.db.engine}` : what;
  if (p.state === 'running') return ['is up at ', link, `, ${on}.`];
  if (p.state === 'partial') return ['is only partly up at ', link, `: ${noteOf(p)[0]}.`];
  return [`is off. Turn it on to serve ${p.domain}, ${on}.`];
}

function drawHead(p) {
  const working = busy.get(p.path) || busy.get('*');
  const up = isUp(p);
  const button = (text, click, primary) => el('button', { type: 'button', class: primary ? 'primary' : undefined, 'data-key': `head ${text}`, disabled: Boolean(working), click }, text);
  $('head').replaceChildren(
    el('h2', {}, p.name),
    el('p', { class: 'lead' }, ...(working ? [working] : sentence(p))),
    el(
      'div',
      { class: 'row' },
      !p.error && !up && button('Start', () => act(p, 'up', 'Starting…'), true),
      !p.error && up && el('a', { class: 'button primary', href: p.url, target: '_blank', rel: 'noopener noreferrer' }, 'Open site'),
      !p.error && p.state === 'partial' && button('Start again', () => act(p, 'up', 'Starting…')),
      !p.error && up && button('Restart', () => act(p, 'restart', 'Restarting…')),
      !p.error && up && button('Stop', () => act(p, 'down', 'Stopping…')),
      !up && el('button', { type: 'button', class: 'plain', 'data-key': 'head forget', disabled: Boolean(working), click: () => forget(p) }, 'Remove from list'),
      !p.error && el('span', { class: 'cli', title: 'The same thing from a terminal, in the project folder' }, `$ ${command(p)}`),
    ),
  );
}

// ---------- the file, with what each line is doing ----------

/** `[text, bad, log]` for one line of litenv.toml, or null. `log` names the log to offer. */
function about(p, section, key) {
  const own = (name) => p.services.find((s) => s.name === name);
  const shared = (name) => state.shared.find((s) => s.name === name);
  const tell = (s, log) => s && [s.running ? `running${s.port ? ` on ${s.port}` : ''}` : 'stopped', !s.running, log && s.name];
  if (!section && key === 'domain') return p.linked ? ['in the hosts file', false] : ['not in the hosts file yet', false];
  if (!section && key === 'server') return tell(shared('apache') || shared('nginx'), false);
  if (section === 'php' && key === 'version') {
    const workers = p.services.filter((s) => s.name.startsWith('php-'));
    if (!workers.length) return null;
    const up = workers.filter((s) => s.running).length;
    return [`${up} of ${workers.length} worker${workers.length === 1 ? '' : 's'} running`, up < workers.length, workers[0].name];
  }
  if (section === 'db' && key === 'engine' && p.db) return tell(shared(p.db.engine), true);
  if (section === 'services') return tell(shared(key), true);
  if (section === 'app' && key === 'command') return tell(own(`app-${p.domain}`), true);
  if (section === 'processes') return tell(own(`proc-${p.domain}-${key}`), true);
  return null;
}

function file(p, box) {
  const text = files.get(p.path) ?? '';
  let section = '';
  const lines = text.replace(/\n+$/, '').split('\n').map((line) => {
    section = line.match(/^\s*\[([\w-]+)\]/)?.[1] ?? section;
    const key = line.match(/^\s*([\w-]+)\s*=/)?.[1];
    const said = key && about(p, section, key);
    const [note, bad, log] = said || [];
    return el(
      'li',
      { class: line.trim() ? undefined : 'blank' },
      el('code', { class: /^\s*(\[|#)/.test(line) ? 'head' : undefined }, line || ' '),
      said && el('span', { class: bad ? 'bad' : undefined }, note, log && el('button', { type: 'button', class: 'plain', 'data-key': `line ${log}`, click: () => showLog(log) }, 'log')),
    );
  });
  box.replaceChildren(
    el('p', { class: 'filename' }, el('b', {}, 'litenv.toml'), el('span', { class: 'hint mono' }, p.path)),
    el('ol', { class: 'toml' }, ...lines),
    el('p', { class: 'hint gap' }, state.ca_trusted ? 'Edit the file, save it, then restart.' : 'Edit the file, save it, then restart. HTTPS is not trusted yet: run litenv trust once in a terminal.'),
  );
}

let wantedLog = null;

function showLog(name) {
  wantedLog = name;
  tab = 'log';
  drawnFor = '';
  drawPage();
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
    notice(`${p.name} is off the list, and its domain and database name are free for another project. Its files were not changed.`, 'good');
  });
}

// ---------- tabs ----------

const TABS = {
  file: { label: 'File', open: file },
  log: { label: 'Log', open: logs },
  database: { label: 'Database', open: database },
  check: { label: 'Check', open: check },
};

function tabs() {
  const names = Object.keys(TABS);
  const go = (name) => {
    tab = name;
    drawnFor = '';
    drawPage();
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

function logs(p, box) {
  const names = ['nginx-error', 'nginx-access', 'apache-error', 'apache-access', ...(p.services || []).map((s) => s.name)];
  if (p.db) names.push(p.db.engine);
  const pick = el('select', { id: 'log-name' }, ...names.map((n) => el('option', { value: n }, n)));
  // What stopped is what you came to read; otherwise the project's own output, else the web server's.
  pick.value = wantedLog || stoppedParts(p)[0] || (p.services || []).find((s) => !s.name.startsWith('php-'))?.name || 'nginx-access';
  wantedLog = null;
  if (!pick.value) pick.value = 'nginx-access';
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
    // Some programs colour their logs; the codes mean nothing on a page.
    text = text.replace(/\x1b\[[0-9;]*m/g, '');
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
        el('td', { class: 'end' }, el('button', { type: 'button', 'aria-label': `Back up ${d}`, click: () => run(`Backing up ${d}…`, async () => `Saved ${(await tool('db_backup', { dir: p.path, name: d })).file}`) }, 'Back up')),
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
