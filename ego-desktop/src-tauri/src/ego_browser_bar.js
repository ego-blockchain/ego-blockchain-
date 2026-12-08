(() => {
  if (window.top !== window || window.__egoBrowserBar) return;
  window.__egoBrowserBar = true;
  const TOKEN = __EGO_TOKEN__;
  const TAB = __EGO_TAB__;
  const PORT = __EGO_PORT__;
  const SITE_PORTS = __EGO_SITE_PORTS__;
  const STRIP = 34;
  const TOOLS = 40;
  const BAR = STRIP + TOOLS;
  const FONT = 'system-ui,-apple-system,Segoe UI,sans-serif';
  const stringify = JSON.stringify.bind(JSON);

  const send = (msg) => {
    const ipc = window.__TAURI_IPC__;
    if (typeof ipc !== 'function') return;
    msg.t = TOKEN;
    ipc({ cmd: '__initialized', callback: 0, error: 0, url: 'ego-browser:' + stringify(msg) });
  };

  const isStart = () => location.hostname === 'localhost' && location.port === String(PORT) && location.pathname === '/' && !location.search;

  const portSite = () => {
    if (!SITE_PORTS || location.protocol !== 'http:' || !['localhost', '127.0.0.1', '[::1]'].includes(location.hostname)) return false;
    const p = Number(location.port);
    return p >= SITE_PORTS[0] && p <= SITE_PORTS[1];
  };

  const isEo = () => /\.eo\.localhost$/i.test(location.hostname) || portSite();

  const siteName = () => {
    const m = location.hostname.match(/^(?:www\.)?([a-z0-9-]+)\.eo\.localhost$/i);
    if (m) return m[1].toLowerCase();
    if (portSite() && state && state.sec && state.sec.kind === 'eo' && state.sec.name) return String(state.sec.name);
    return '';
  };

  const shown = () => {
    if (isStart()) return '';
    const site = siteName();
    if (site) {
      const rest = location.pathname + location.search;
      return site + '.eo' + (rest === '/' ? '' : rest);
    }
    const href = location.href;
    return location.pathname === '/' && !location.search && !location.hash ? href.replace(/\/$/, '') : href;
  };

  const target = (text) => {
    const t = text.trim();
    if (!t) return null;
    if (/^https?:\/\//i.test(t)) return t;
    if (!/\s/.test(t)) {
      const host = t.split(/[\/?#]/)[0];
      const bare = host.replace(/:\d+$/, '').toLowerCase();
      if (bare === 'localhost' || /^\d{1,3}(\.\d{1,3}){3}$/.test(bare)) return 'http://' + t;
      const dot = bare.lastIndexOf('.');
      const tld = dot > 0 ? bare.slice(dot + 1) : '';
      if (/^[a-z]{2,63}$/.test(tld)) return (tld === 'eo' ? 'http://' : 'https://') + t;
    }
    return 'https://www.google.com/search?q=' + encodeURIComponent(t);
  };

  const make = (tag, css, text) => {
    const el = document.createElement(tag);
    el.style.cssText = css;
    if (text) el.textContent = text;
    return el;
  };

  const hover = (el, on, off) => {
    el.addEventListener('mouseenter', () => { el.style.background = on; });
    el.addEventListener('mouseleave', () => { el.style.background = off(); });
  };

  const button = (label, title, size, onClick) => {
    const b = make('button', 'all:initial;cursor:pointer;flex:none;width:' + size + 'px;height:' + size + 'px;border-radius:8px;display:flex;align-items:center;justify-content:center;color:#d1d5db;font:600 18px/1 ' + FONT + ';', label);
    b.title = title;
    hover(b, '#374151', () => 'transparent');
    b.addEventListener('click', (e) => { e.preventDefault(); onClick(); });
    return b;
  };

  let state = null;
  let strip = null;
  let input = null;
  let chip = null;
  let panel = null;
  let hostEl = null;
  let shownSec = null;

  const SVG = 'http://www.w3.org/2000/svg';
  const PATHS = {
    lock: 'M5 7V5.5a3 3 0 0 1 6 0V7M4 7h8a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V8a1 1 0 0 1 1-1z',
    shield: 'M8 1.5l5.5 2v4.2c0 3.3-2.3 5.8-5.5 6.8-3.2-1-5.5-3.5-5.5-6.8V3.5zM5.6 8.1l1.7 1.7 3.2-3.4',
    warn: 'M8 2l6.5 11.5h-13zM8 6.5v3.2M8 11.8v.2',
    dot: 'M8 5.5a2.5 2.5 0 1 1 0 5 2.5 2.5 0 0 1 0-5z',
  };

  const icon = (name, color, size) => {
    const svg = document.createElementNS(SVG, 'svg');
    svg.setAttribute('viewBox', '0 0 16 16');
    svg.setAttribute('width', String(size || 14));
    svg.setAttribute('height', String(size || 14));
    svg.style.cssText = 'flex:none;display:block;';
    const p = document.createElementNS(SVG, 'path');
    p.setAttribute('d', PATHS[name]);
    p.setAttribute('fill', 'none');
    p.setAttribute('stroke', color);
    p.setAttribute('stroke-width', '1.6');
    p.setAttribute('stroke-linecap', 'round');
    p.setAttribute('stroke-linejoin', 'round');
    svg.appendChild(p);
    return svg;
  };

  const shortAddr = (a) => (a && a.length > 20 ? a.slice(0, 12) + '…' + a.slice(-6) : a || '');

  const isPrivateHost = (h) => h === 'localhost' || h.endsWith('.localhost') || /^127\./.test(h) || /^10\./.test(h) || /^192\.168\./.test(h) || /^172\.(1[6-9]|2\d|3[01])\./.test(h) || h === '[::1]';

  const security = () => {
    if (isStart()) return null;
    const host = location.hostname;
    if (isEo()) {
      const s = state && state.sec && state.sec.kind === 'eo' ? state.sec : null;
      const base = s && s.name ? s.name : siteName();
      const name = base ? base + '.eo' : 'this site';
      const p2p = 'It comes peer-to-peer from the computers that keep it, not from one server.';
      const files = 'Every file is checked against its fingerprint (BLAKE2s) before it is shown.';
      const link = 'Ego computers talk to each other over X25519 + ML-KEM-768, a post-quantum key exchange.';
      const nossl = 'No SSL certificate is needed: the page reaches this window from inside this computer.';
      if (!s) return { icon: 'shield', color: '#9ca3af', label: 'Checking', title: 'Checking ' + name, lines: ['Checking who signed this site…'] };
      if (!s.owner && !s.mine) return { icon: 'warn', color: '#9ca3af', label: 'Not registered', title: name + ' has no owner', lines: ['Nobody owns ' + name + ' on the Ego chain right now, so nothing on this page is verified.'] };
      if (s.mine) return { icon: 'shield', color: '#d2eb2b', label: 'Your site', title: 'Your own site', owner: s.owner, lines: ['This computer serves ' + name + ' from your own files.', s.quantum ? 'Visitors check it with your Ed25519 and Dilithium (ML-DSA-44, post-quantum) signatures.' : 'Visitors check it with your Ed25519 signature.', link] };
      if (!s.signed) return { icon: 'warn', color: '#fbbf24', label: 'Not verified yet', title: name + ' is not verified yet', owner: s.owner, lines: ['The signed file list for this site has not been checked yet. Reload in a moment.'] };
      if (s.quantum) return { icon: 'shield', color: '#d2eb2b', label: 'Quantum-safe', title: 'Verified Ego site', owner: s.owner, lines: [p2p, files, 'The owner signed the file list with Ed25519 and Dilithium (ML-DSA-44, post-quantum), and that Dilithium key is pinned on the Ego chain.', link, nossl] };
      return { icon: 'shield', color: '#2dd4bf', label: 'Verified', title: 'Verified Ego site', owner: s.owner, lines: [p2p, files, 'The owner signed the file list with Ed25519. It has no post-quantum signature yet; that comes when the owner updates Ego Desktop.', link, nossl] };
    }
    if (location.protocol === 'https:') return { icon: 'lock', color: '#34d399', label: 'Secure', title: 'Secure connection (HTTPS)', lines: ['The connection to ' + host + ' is encrypted with HTTPS (TLS).', 'The site\'s SSL certificate was checked, so this really is ' + host + '.'] };
    if (isPrivateHost(host)) return { icon: 'dot', color: '#9ca3af', label: 'This computer', title: 'Local page', lines: ['This page comes from a program on this computer or your local network.'] };
    return { icon: 'warn', color: '#f87171', label: 'Not secure', title: 'Not secure (HTTP)', lines: ['This page is not encrypted. Others on the network can read or change it.', 'Don\'t type passwords or card numbers here.'] };
  };

  const fillPanel = (sec) => {
    panel.replaceChildren();
    const head = make('div', 'all:initial;display:flex;align-items:center;gap:8px;margin-bottom:10px;');
    head.append(icon(sec.icon, sec.color, 18), make('span', 'all:initial;color:' + sec.color + ';font:600 14px ' + FONT + ';', sec.title));
    panel.appendChild(head);
    for (const line of sec.lines) {
      const row = make('div', 'all:initial;display:flex;gap:8px;margin:6px 0;color:#d1d5db;font:13px/1.5 ' + FONT + ';');
      row.append(make('span', 'all:initial;flex:none;width:6px;height:6px;margin-top:7px;border-radius:50%;background:' + sec.color + ';'), make('span', 'all:initial;color:inherit;font:inherit;', line));
      panel.appendChild(row);
    }
    if (sec.owner) {
      const own = make('div', 'all:initial;display:block;margin-top:10px;padding-top:10px;border-top:1px solid #374151;color:#9ca3af;font:12px ' + FONT + ';', 'Owner on the Ego chain: ');
      own.appendChild(make('span', 'all:initial;color:#e5e7eb;font:12px ui-monospace,SFMono-Regular,Consolas,monospace;', shortAddr(sec.owner)));
      own.title = sec.owner;
      panel.appendChild(own);
    }
  };

  const closePanel = () => { if (panel) panel.style.display = 'none'; };

  const renderSecurity = () => {
    if (!chip) return;
    const sec = security();
    shownSec = sec;
    if (!sec) {
      chip.style.display = 'none';
      closePanel();
      return;
    }
    chip.style.display = 'flex';
    chip.replaceChildren(icon(sec.icon, sec.color), make('span', 'all:initial;color:' + sec.color + ';font:600 12px ' + FONT + ';white-space:nowrap;', sec.label));
    chip.title = sec.title + ' (click for details)';
    if (panel.style.display !== 'none') fillPanel(sec);
  };

  const ownTitle = () => (document.title || '').trim() || (isStart() ? 'New tab' : shown().replace(/^https?:\/\/(www\.)?/, '').split('/')[0]) || 'New tab';

  const tabList = () => {
    const list = state && state.tabs.some((t) => t.id === TAB) ? state.tabs : [{ id: TAB, title: ownTitle(), shown: shown() }];
    return list.map((t) => (t.id === TAB ? { id: t.id, title: ownTitle(), shown: shown() } : t));
  };

  const renderTabs = () => {
    if (!strip) return;
    while (strip.firstChild) strip.removeChild(strip.firstChild);
    for (const t of tabList()) {
      const on = t.id === TAB;
      const bg = on ? '#111827' : 'transparent';
      const tab = make('div', 'all:initial;box-sizing:border-box;flex:0 1 220px;min-width:60px;height:30px;display:flex;align-items:center;gap:6px;padding:0 6px 0 12px;border-radius:9px 9px 0 0;cursor:default;user-select:none;background:' + bg + ';color:' + (on ? '#f3f4f6' : '#9ca3af') + ';font:12px ' + FONT + ';');
      tab.title = t.shown || t.title;
      if (!on) hover(tab, '#1f2937', () => bg);
      const name = make('span', 'all:initial;flex:1;min-width:0;overflow:hidden;white-space:nowrap;text-overflow:ellipsis;color:inherit;font:inherit;', t.title || 'New tab');
      const x = make('span', 'all:initial;flex:none;width:18px;height:18px;border-radius:5px;display:flex;align-items:center;justify-content:center;cursor:pointer;color:inherit;font:15px/1 ' + FONT + ';', '×');
      x.title = 'Close tab (Ctrl+W)';
      hover(x, '#374151', () => 'transparent');
      x.addEventListener('click', (e) => { e.stopPropagation(); send({ cmd: 'close', id: t.id }); });
      tab.addEventListener('click', () => { if (!on) send({ cmd: 'switch', id: t.id }); });
      tab.addEventListener('auxclick', (e) => { if (e.button === 1) { e.preventDefault(); send({ cmd: 'close', id: t.id }); } });
      tab.appendChild(name);
      tab.appendChild(x);
      strip.appendChild(tab);
    }
    const plus = button('+', 'New tab (Ctrl+T)', 26, () => send({ cmd: 'new' }));
    plus.style.marginBottom = '2px';
    strip.appendChild(plus);
  };

  Object.defineProperty(window, '__egoBrowserTabs', {
    value: (t, s) => {
      if (t !== TOKEN || !s || !Array.isArray(s.tabs)) return;
      state = s;
      renderTabs();
      renderSecurity();
      sync();
    },
    writable: false,
    configurable: false,
    enumerable: false,
  });

  if (isEo()) {
    const waiting = new Map();
    let nextReq = 1;
    const call = (op, args) =>
      new Promise((resolve, reject) => {
        const req = nextReq++;
        waiting.set(req, { resolve, reject });
        send(Object.assign({ cmd: 'db', req, op }, args));
        setTimeout(() => {
          if (waiting.delete(req)) reject(new Error('Ego did not answer in time.'));
        }, 120000);
      });
    Object.defineProperty(window, '__egoBrowserReply', {
      value: (t, req, ok, data) => {
        if (t !== TOKEN) return;
        const w = waiting.get(req);
        if (!w) return;
        waiting.delete(req);
        if (ok) w.resolve(data);
        else w.reject(new Error(String(data)));
      },
      writable: false,
      configurable: false,
      enumerable: false,
    });
    const name = (v, what) => {
      if (typeof v !== 'string' || !v) throw new TypeError(what + ' must be a non-empty string');
      return v;
    };
    const encode = (value) => {
      const text = JSON.stringify(value === undefined ? null : value);
      if (text === undefined) throw new TypeError('The value must be JSON: objects, arrays, strings, numbers, true, false or null');
      return text;
    };
    const newKey = () => Date.now().toString(36) + '-' + Array.from(crypto.getRandomValues(new Uint8Array(6)), (b) => b.toString(16).padStart(2, '0')).join('');
    const db = Object.freeze({
      me: () => call('me', {}),
      put: (col, key, value) => call('put', { col: name(col, 'collection'), key: name(key, 'key'), value: encode(value) }),
      add: (col, value) => {
        const key = newKey();
        return call('put', { col: name(col, 'collection'), key, value: encode(value) });
      },
      get: (col, key, author) => call('get', { col: name(col, 'collection'), key: name(key, 'key'), author: author || '' }),
      list: (col, opts) => call('list', { col: name(col, 'collection'), author: (opts && opts.author) || '', limit: Math.max(1, Math.min(500, (opts && opts.limit) || 100)) }),
      delete: (col, key) => call('delete', { col: name(col, 'collection'), key: name(key, 'key') }),
      hide: (col, author, key) => call('hide', { col: name(col, 'collection'), author: name(author, 'author'), key: name(key, 'key') }),
      unhide: (col, author, key) => call('unhide', { col: name(col, 'collection'), author: name(author, 'author'), key: name(key, 'key') }),
    });
    const encodeArgs = (a) => {
      if (a === undefined || a === null || a === '') return { t: 'none' };
      if (typeof a === 'string') return { t: 'text', v: a };
      if (typeof a === 'number' || typeof a === 'bigint') return { t: 'u64', v: [String(a)] };
      if (Array.isArray(a)) return { t: 'u64', v: a.map((x) => String(x)) };
      if (typeof a === 'object' && typeof a.hex === 'string') return { t: 'hex', v: a.hex };
      throw new TypeError('Arguments must be text, a number, a list of numbers, or { hex: "…" }');
    };
    const pick = (opts) => (opts && typeof opts.contract === 'string' ? opts.contract : '');
    let appContract = '';
    const api = {
      version: 1,
      db,
      get contract() {
        return (state && state.app && state.app.contract) || appContract;
      },
      app: () =>
        call('app', {}).then((a) => {
          if (a && a.contract) appContract = a.contract;
          return a;
        }),
      account: () => call('account', {}),
      read: (fn, args, opts) => call('c.read', { entry: name(fn, 'function'), args: encodeArgs(args), contract: pick(opts) }),
      send: (fn, args, opts) => call('c.send', { entry: name(fn, 'function'), args: encodeArgs(args), contract: pick(opts) }),
      activity: (limit, opts) => call('c.activity', { limit: Math.max(1, Math.min(1000, Number(limit) || 100)), contract: pick(opts) }),
      state: (key, prefix, opts) => call('c.state', { key: key || '', prefix: prefix || '', contract: pick(opts) }),
    };
    Object.defineProperty(window, 'ego', { value: Object.freeze(api), writable: false, configurable: false, enumerable: false });
  }

  let sentTitle = null;
  let titleTimer = 0;
  const reportTitle = () => {
    clearTimeout(titleTimer);
    titleTimer = setTimeout(() => {
      const t = (document.title || '').trim().slice(0, 100);
      if (t && t !== sentTitle) {
        sentTitle = t;
        send({ cmd: 'title', title: t });
      }
      renderTabs();
    }, 250);
  };

  const step = (by) => {
    const list = tabList();
    const i = list.findIndex((t) => t.id === TAB);
    if (list.length < 2 || i < 0) return;
    send({ cmd: 'switch', id: list[(i + by + list.length) % list.length].id });
  };

  const mount = () => {
    const html = document.documentElement;
    if (!html || hostEl) return;
    const host = make('ego-browser-bar', 'all:initial;position:fixed;top:0;left:0;right:0;height:' + BAR + 'px;z-index:2147483647;display:block;');
    hostEl = host;
    const root = host.attachShadow({ mode: 'closed' });
    const frame = make('div', 'all:initial;position:relative;box-sizing:border-box;height:' + BAR + 'px;display:flex;flex-direction:column;background:#030712;font:13px ' + FONT + ';');
    strip = make('div', 'all:initial;box-sizing:border-box;height:' + STRIP + 'px;display:flex;align-items:flex-end;gap:2px;padding:0 8px;overflow:hidden;');
    const bar = make('div', 'all:initial;box-sizing:border-box;height:' + TOOLS + 'px;display:flex;align-items:center;gap:4px;padding:0 8px;background:#111827;border-bottom:1px solid #374151;font:13px ' + FONT + ';');
    bar.appendChild(button('‹', 'Back', 30, () => history.back()));
    bar.appendChild(button('›', 'Forward', 30, () => history.forward()));
    bar.appendChild(button('↻', 'Reload', 30, () => location.reload()));
    chip = make('button', 'all:initial;cursor:pointer;flex:none;display:none;align-items:center;gap:6px;height:30px;padding:0 10px;margin-left:4px;border-radius:999px;background:#1f2937;border:1px solid #374151;');
    chip.addEventListener('click', (e) => {
      e.preventDefault();
      if (!shownSec) return;
      if (panel.style.display === 'none') {
        fillPanel(shownSec);
        panel.style.left = chip.offsetLeft + 'px';
        panel.style.display = 'block';
      } else closePanel();
    });
    bar.appendChild(chip);
    panel = make('div', 'all:initial;display:none;position:absolute;top:' + (BAR + 6) + 'px;left:110px;width:380px;max-width:calc(100vw - 24px);box-sizing:border-box;padding:14px 16px;border-radius:14px;background:#111827;border:1px solid #374151;box-shadow:0 18px 50px rgba(0,0,0,0.55);');
    const form = make('form', 'all:initial;flex:1;display:flex;align-items:center;margin:0 4px;');
    input = make('input', 'all:initial;box-sizing:border-box;width:100%;height:30px;padding:0 12px;border-radius:999px;background:#1f2937;border:1px solid #374151;color:#f3f4f6;font:13px ui-monospace,SFMono-Regular,Consolas,monospace;');
    input.spellcheck = false;
    input.autocomplete = 'off';
    input.placeholder = 'Type a .eo name, an address or a search';
    input.value = shown();
    input.addEventListener('focus', () => { input.style.borderColor = '#3b82f6'; input.select(); });
    input.addEventListener('blur', () => { input.style.borderColor = '#374151'; });
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      const to = target(input.value);
      if (to) location.href = to;
    });
    form.appendChild(input);
    bar.appendChild(form);
    frame.appendChild(strip);
    frame.appendChild(bar);
    frame.appendChild(panel);
    root.appendChild(frame);
    html.appendChild(host);
    html.style.setProperty('margin-top', BAR + 'px', 'important');
    new MutationObserver(() => {
      if (!host.isConnected && document.documentElement) document.documentElement.appendChild(host);
    }).observe(html, { childList: true });
    renderTabs();
    renderSecurity();
    document.addEventListener('mousedown', (e) => { if (e.target !== host) closePanel(); }, true);
  };

  const sayReady = (tries) => {
    if (typeof window.__TAURI_IPC__ === 'function') send({ cmd: 'ready' });
    else if (tries > 0) setTimeout(() => sayReady(tries - 1), 20);
  };

  const settle = () => {
    mount();
    const html = document.documentElement;
    if (hostEl && html && hostEl.nextSibling) html.appendChild(hostEl);
    if (document.head) new MutationObserver(reportTitle).observe(document.head, { childList: true, subtree: true, characterData: true });
    reportTitle();
    renderTabs();
    if (isStart() && input) setTimeout(() => input.focus(), 0);
    sayReady(50);
  };

  if (document.documentElement) mount();
  else {
    const early = new MutationObserver(() => {
      if (!document.documentElement) return;
      early.disconnect();
      mount();
    });
    early.observe(document, { childList: true });
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', settle, { once: true });
  else settle();
  window.addEventListener('load', reportTitle);

  const sync = () => { if (input && input.getRootNode().activeElement !== input) input.value = shown(); };
  window.addEventListener('popstate', sync);
  window.addEventListener('hashchange', sync);
  for (const k of ['pushState', 'replaceState']) {
    const orig = history[k];
    history[k] = function (...args) { const r = orig.apply(this, args); sync(); return r; };
  }

  document.addEventListener('keydown', (e) => {
    const mod = e.ctrlKey || e.metaKey;
    const k = e.key;
    let hit = true;
    if (k === 'Escape' && panel && panel.style.display !== 'none') {
      closePanel();
      return;
    }
    if (mod && (k === 'l' || k === 'L') && input) input.focus();
    else if (mod && !e.shiftKey && (k === 't' || k === 'T')) send({ cmd: 'new' + (e.isTrusted ? 'T' : 'S') });
    else if (mod && !e.shiftKey && (k === 'w' || k === 'W')) send({ cmd: 'close', id: TAB + (e.isTrusted ? 'T' : 'S') });
    else if (e.ctrlKey && k === 'Tab') step(e.shiftKey ? -1 : 1);
    else if (mod && /^[1-9]$/.test(k)) {
      const list = tabList();
      const t = k === '9' ? list[list.length - 1] : list[Number(k) - 1];
      if (t && t.id !== TAB) send({ cmd: 'switch', id: t.id });
    }
    else if (e.altKey && k === 'ArrowLeft') history.back();
    else if (e.altKey && k === 'ArrowRight') history.forward();
    else hit = false;
    if (hit) { e.preventDefault(); e.stopPropagation(); }
  }, true);

  const linkFrom = (e) => {
    const a = e.target && e.target.closest ? e.target.closest('a[href]') : null;
    return a && /^https?:/i.test(a.href) ? a : null;
  };

  document.addEventListener('click', (e) => {
    const a = linkFrom(e);
    if (!a) return;
    if (e.ctrlKey || e.metaKey) { e.preventDefault(); send({ cmd: 'new', url: a.href, bg: !e.shiftKey }); }
    else if (a.target === '_blank') { e.preventDefault(); send({ cmd: 'new', url: a.href }); }
  }, true);

  document.addEventListener('auxclick', (e) => {
    if (e.button !== 1) return;
    const a = linkFrom(e);
    if (a) { e.preventDefault(); send({ cmd: 'new', url: a.href, bg: true }); }
  }, true);
})();
