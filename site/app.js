// Folder demo: the same `php -v`, a different answer per folder.
const term = document.querySelector('.term');
const folders = document.querySelectorAll('.folders button');
const line = (cls, text) => {
  const el = document.createElement('span');
  el.className = cls;
  el.textContent = text;
  return el;
};
folders.forEach((button) => {
  button.addEventListener('click', () => {
    folders.forEach((b) => b.setAttribute('aria-pressed', String(b === button)));
    const { dir, version, missing } = button.dataset;
    const prompt = line('ps', `PS C:\\code\\${dir}> `);
    const parts = [prompt, 'php -v\n'];
    if (missing) {
      parts.push(`litenv (php): this project wants php ${missing}, which is not installed. Fix: litenv install php ${missing}`);
    } else {
      parts.push(line('ver', `PHP ${version}`), '(cli) (NTS) · Copyright (c) The PHP Group');
    }
    term.replaceChildren(...parts);
  });
});

// Install tabs.
const tabs = document.querySelectorAll('.tabs button');
tabs.forEach((tab) => {
  tab.addEventListener('click', () => {
    tabs.forEach((t) => t.setAttribute('aria-selected', String(t === tab)));
    document.querySelectorAll('[data-os]').forEach((p) => { p.hidden = p.dataset.os !== tab.dataset.tab; });
  });
});
if (/Linux/.test(navigator.userAgent) && !/Android/.test(navigator.userAgent)) {
  document.querySelector('[data-tab="linux"]').click();
}

// Copy buttons.
document.querySelectorAll('.copy').forEach((button) => {
  const label = button.textContent;
  button.addEventListener('click', async () => {
    const pre = button.parentElement.querySelector('pre');
    try {
      await navigator.clipboard.writeText(pre.textContent.trim());
      button.textContent = button.dataset.done;
    } catch {
      getSelection().selectAllChildren(pre); // no clipboard access: leave it selected
    }
    setTimeout(() => { button.textContent = label; }, 1600);
  });
});
