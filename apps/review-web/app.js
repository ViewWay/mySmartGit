/* Branchline Web 审查页（无构建步骤，纯浏览器脚本）。
 *
 * 两种接入方式，页面代码完全相同：
 *   - 局域网直连：桌面端在 `/branchline/review/web/` 托管本页，API 用 fetch 直达桌面端，
 *     令牌来自分享链接 `?token=…`（也放在 X-Branchline-Token 头）。
 *   - 经中继：review-hub 在 `/review/` 托管本页，API 请求封装成 WebSocket 帧
 *     `{t:'req', id, method, path, headers:[[k,v]], body(base64)}` 发给 `wss://HOST/hub?token=TEAM&role=web`，
 *     中继转给持有该仓库的桌面端并回 `{t:'res', id, status, contentType, body}`。
 * 仓库由链接里的 `#identity` 指定（有多个仓库时也可在顶部切换）。
 */
(() => {
  'use strict';

  const API = '/branchline/review/web/api';
  const POLL_MS = 3000;
  const RELAYED = !location.pathname.startsWith('/branchline/');
  const params = new URLSearchParams(location.search);
  const TOKEN = (params.get('token') || '').trim();
  const AUTHOR_KEY = 'branchline.review.author';

  const state = {
    repositories: [],
    identity: location.hash.replace(/^#/, '').trim(),
    view: 'files',
    path: '',
    entries: [],
    file: null,
    ref: '',
    commits: [],
    log: null,
    diff: null,
    threads: [],
    threadsKey: '',
    selection: null, // { line, endLine, side }
    author: localStorage.getItem(AUTHOR_KEY) || '',
    pendingComposer: null, // textarea 草稿，刷新线程时保留
    replyDrafts: new Map(), // threadId → { open, draft }，重绘线程卡片时保留回复输入
    renderedThreads: null, // 已重绘的 /threads 响应签名；null 表示下次轮询必须重绘
    online: false,
  };

  // ------------------------------------------------------------------ 传输层

  function withToken(path) {
    return `${path}${path.includes('?') ? '&' : '?'}token=${encodeURIComponent(TOKEN)}`;
  }

  async function directRequest(method, path, body) {
    const response = await fetch(withToken(API + path), {
      method,
      headers: {
        'X-Branchline-Token': TOKEN,
        ...(body ? { 'content-type': 'application/json' } : {}),
      },
      body: body ? JSON.stringify(body) : undefined,
    });
    const text = await response.text();
    if (response.status === 403) throw new Error('令牌无效，请向发起人重新索取分享链接');
    if (!response.ok) throw new Error(errorOf(text, response.status));
    return text ? JSON.parse(text) : null;
  }

  // WebSocket 中继：按 id 配对，断线指数退避重连。
  const relay = { socket: null, nextId: 1, pending: new Map(), backoff: 500, timer: null, desktops: 0 };

  function relayConnect() {
    const protocol = location.protocol === 'https:' ? 'wss' : 'ws';
    const url = `${protocol}://${location.host}/hub?token=${encodeURIComponent(TOKEN)}&role=web`;
    let socket;
    try {
      socket = new WebSocket(url);
    } catch (error) {
      scheduleReconnect();
      return;
    }
    relay.socket = socket;
    socket.addEventListener('open', () => {
      relay.backoff = 500;
      state.online = true;
      renderConnection();
    });
    socket.addEventListener('message', (event) => {
      let message;
      try {
        message = JSON.parse(event.data);
      } catch {
        return;
      }
      if (message.t === 'res') {
        const entry = relay.pending.get(String(message.id));
        if (!entry) return;
        relay.pending.delete(String(message.id));
        clearTimeout(entry.timer);
        const text = message.body ? utf8(base64ToBytes(message.body)) : '';
        if (message.status === 403) entry.reject(new Error('团队令牌无效'));
        else if (message.status >= 400) entry.reject(new Error(errorOf(text, message.status)));
        else entry.resolve(text ? JSON.parse(text) : null);
      } else if (message.t === 'desktops') {
        relay.desktops = Array.isArray(message.desktops) ? message.desktops.length : 0;
        renderConnection();
      } else if (message.t === 'error') {
        toast(message.message || '中继返回错误', true);
      }
    });
    socket.addEventListener('close', () => {
      state.online = false;
      for (const [, entry] of relay.pending) {
        clearTimeout(entry.timer);
        entry.reject(new Error('与中继的连接已断开'));
      }
      relay.pending.clear();
      renderConnection();
      scheduleReconnect();
    });
    socket.addEventListener('error', () => {
      socket.close();
    });
  }

  function scheduleReconnect() {
    clearTimeout(relay.timer);
    relay.timer = setTimeout(relayConnect, relay.backoff);
    relay.backoff = Math.min(relay.backoff * 2, 10000);
  }

  function relayRequest(method, path, body) {
    if (!relay.socket || relay.socket.readyState !== WebSocket.OPEN) {
      return Promise.reject(new Error(state.online ? '正在连接中继…' : '中继未连接'));
    }
    const id = `w${relay.nextId++}`;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        relay.pending.delete(id);
        reject(new Error('中继请求超时（没有在线的桌面端响应）'));
      }, 25000);
      relay.pending.set(id, { resolve, reject, timer });
      relay.socket.send(JSON.stringify({
        t: 'req',
        id,
        method,
        path: withToken(API + path),
        query: {},
        headers: [['X-Branchline-Token', TOKEN]],
        body: body ? bytesToBase64(utf8(JSON.stringify(body))) : '',
      }));
    });
  }

  const request = RELAYED ? relayRequest : directRequest;

  function errorOf(text, status) {
    try {
      const value = JSON.parse(text);
      if (value && value.error) return String(value.error);
    } catch {
      /* 非 JSON */
    }
    return `请求失败（HTTP ${status}）${text ? `：${text.slice(0, 120)}` : ''}`;
  }

  function utf8(bytes) {
    return new TextDecoder().decode(bytes);
  }

  function base64ToBytes(text) {
    const binary = atob(text);
    const bytes = new Uint8Array(binary.length);
    for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
    return bytes;
  }

  function bytesToBase64(bytes) {
    let binary = '';
    const chunk = 0x8000;
    for (let index = 0; index < bytes.length; index += chunk) {
      binary += String.fromCharCode.apply(null, bytes.subarray(index, index + chunk));
    }
    return btoa(binary);
  }

  // ------------------------------------------------------------------ 工具

  const $ = (selector, root = document) => root.querySelector(selector);
  const esc = (value) => String(value ?? '').replace(/[&<>"']/g, (char) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[char]));
  const identityQuery = () => (state.identity ? `identity=${encodeURIComponent(state.identity)}` : '');

  function relativeTime(seconds) {
    if (!seconds) return '';
    const delta = Date.now() / 1000 - Number(seconds);
    const units = [['年', 31536000], ['个月', 2592000], ['天', 86400], ['小时', 3600], ['分钟', 60]];
    for (const [label, size] of units) {
      if (delta >= size) return `${Math.floor(delta / size)} ${label}前`;
    }
    return '刚刚';
  }

  let toastTimer = null;
  function toast(message, isError = false) {
    const node = $('#toast');
    node.textContent = message;
    node.classList.toggle('error', Boolean(isError));
    node.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { node.hidden = true; }, isError ? 5000 : 2200);
  }

  function fileName(path) {
    return path.split('/').pop() || path;
  }

  // ------------------------------------------------------------------ 线程模型

  function threadsFor(reference, filePath) {
    return state.threads
      .filter((thread) => (thread.reference || '') === reference && (!filePath || thread.filePath === filePath))
      .sort((a, b) => a.line - b.line || a.createdAt.localeCompare(b.createdAt));
  }

  function openCount(threads) {
    return threads.filter((thread) => !thread.resolved).length;
  }

  function byLine(threads) {
    const map = new Map();
    for (const thread of threads) {
      const end = thread.endLine && thread.endLine > thread.line ? thread.endLine : thread.line;
      for (let line = thread.line; line <= end; line += 1) {
        const side = thread.side === 'old' ? 'old' : 'new';
        if (!map.has(line)) map.set(line, { new: [], old: [] });
        map.get(line)[side].push(thread);
      }
    }
    return map;
  }

  async function refreshThreads({ force = false } = {}) {
    if (!state.repositories.length) return;
    const key = `${state.identity}|${state.view}|${state.ref}|${state.path}`;
    let next;
    try {
      next = await request('GET', `/threads?${identityQuery()}`);
    } catch (error) {
      if (state.online) toast(error.message, true);
      return;
    }
    state.threads = Array.isArray(next) ? next : [];
    const signature = JSON.stringify(state.threads);
    if (key !== state.threadsKey) {
      state.threadsKey = key;
      state.renderedThreads = null;
      return;
    }
    renderThreadsCount();
    // 无变化不重绘：重绘会清空回复输入、打断输入法合成、把长文件滚回顶部。
    if (!force && signature === state.renderedThreads) return;
    // 正在输入时推迟到下一次轮询；未提交的草稿由 state.replyDrafts 兜住。
    if (!force && isTyping()) return;
    if (state.view === 'threads') renderThreadList();
    else if (state.file) renderFile();
    else if (state.diff) renderDiff();
    state.renderedThreads = signature;
  }

  function isTyping() {
    return document.activeElement?.tagName === 'TEXTAREA';
  }

  function renderThreadsCount() {
    const count = $('#thread-count');
    const open = openCount(state.threads);
    count.textContent = String(open);
    count.hidden = open === 0;
  }

  function threadCard(thread, { compact = false } = {}) {
    const node = document.createElement('article');
    node.className = `thread${thread.resolved ? ' resolved' : ''}`;
    node.dataset.threadId = thread.id;
    const range = thread.endLine && thread.endLine > thread.line ? `L${thread.line}–L${thread.endLine}` : `L${thread.line}`;
    const side = thread.side === 'old' ? '旧' : '';
    const saved = state.replyDrafts.get(thread.id) || { open: false, draft: '' };
    const current = () => state.replyDrafts.get(thread.id) || { open: false, draft: '' };
    node.innerHTML = `
      <div class="head">
        <strong>${esc(thread.comments[0]?.author || '匿名')}</strong>
        <span>${esc(relativeTime(Date.parse(thread.createdAt) / 1000))}</span>
        <span>${esc(thread.filePath)} ${range}${side ? ` · ${side}` : ''}</span>
        <span class="spacer"></span>
        <span class="status ${thread.resolved ? 'done' : 'open'}">${thread.resolved ? '已解决' : '待处理'}</span>
      </div>
      <div class="comments">${thread.comments.map((comment) => `
        <div class="comment"><div class="meta"><b>${esc(comment.author)}</b> · ${esc(relativeTime(Date.parse(comment.createdAt) / 1000))}</div>${esc(comment.body)}</div>`).join('')}
      </div>
      ${compact ? '' : `<div class="reply${saved.open ? ' open' : ''}"><textarea placeholder="回复…（Enter 发送，Shift+Enter 换行）">${esc(saved.draft)}</textarea>
        <div class="row"><span class="spacer"></span><button type="button" class="btn primary" data-action="reply">回复</button></div></div>
      <div class="actions">
        <button type="button" class="btn small" data-action="toggle-reply">回复</button>
        <button type="button" class="btn small" data-action="resolve">${thread.resolved ? '标记为未解决' : '标记为已解决'}</button>
        <button type="button" class="btn small danger" data-action="delete">删除</button>
      </div>`}
    `;
    node.addEventListener('click', (event) => {
      const button = event.target.closest('button[data-action]');
      if (!button) return;
      const action = button.dataset.action;
      if (action === 'toggle-reply') {
        const reply = node.querySelector('.reply');
        reply?.classList.toggle('open');
        state.replyDrafts.set(thread.id, { ...current(), open: Boolean(reply?.classList.contains('open')) });
        node.querySelector('.reply textarea')?.focus();
      } else if (action === 'reply') {
        const textarea = node.querySelector('.reply textarea');
        const body = textarea.value.trim();
        if (!body) return;
        button.disabled = true;
        request('POST', `/threads/${encodeURIComponent(thread.id)}/comments?${identityQuery()}`, { body, author: state.author })
          .then(() => {
            textarea.value = '';
            state.replyDrafts.delete(thread.id);
            node.querySelector('.reply').classList.remove('open');
            return refreshThreads({ force: true });
          })
          .catch((error) => toast(error.message, true))
          .finally(() => { button.disabled = false; });
      } else if (action === 'resolve') {
        request('POST', `/threads/${encodeURIComponent(thread.id)}/resolved?${identityQuery()}`, { resolved: !thread.resolved })
          .then(() => refreshThreads({ force: true }))
          .catch((error) => toast(error.message, true));
      } else if (action === 'delete') {
        if (!window.confirm('删除这条评论及其回复？')) return;
        request('DELETE', `/threads/${encodeURIComponent(thread.id)}?${identityQuery()}`)
          .then(() => {
            state.replyDrafts.delete(thread.id);
            return refreshThreads({ force: true });
          })
          .catch((error) => toast(error.message, true));
      }
    });
    const textarea = node.querySelector('.reply textarea');
    textarea?.addEventListener('input', () => {
      state.replyDrafts.set(thread.id, { ...current(), draft: textarea.value });
    });
    textarea?.addEventListener('keydown', (event) => {
      if (event.key === 'Enter' && !event.shiftKey) {
        event.preventDefault();
        node.querySelector('button[data-action="reply"]')?.click();
      }
    });
    return node;
  }

  // ------------------------------------------------------------------ 视图：文件

  async function loadTree(path) {
    const result = await request('GET', `/tree?${identityQuery()}&path=${encodeURIComponent(path)}`);
    state.path = path;
    state.entries = result.entries || [];
    renderSide();
  }

  async function openFile(path, ref = '') {
    state.ref = ref;
    state.diff = null;
    state.selection = null;
    const result = await request('GET', `/file?${identityQuery()}&path=${encodeURIComponent(path)}${ref ? `&ref=${encodeURIComponent(ref)}` : ''}`);
    state.file = { ...result, path };
    state.view = 'files';
    syncHash();
    renderTabs();
    renderFile();
    refreshThreads();
  }

  function renderTabs() {
    for (const button of $('#tabs').querySelectorAll('button')) button.classList.toggle('active', button.dataset.view === state.view);
  }

  function renderSide() {
    const body = $('#side-body');
    body.innerHTML = '';
    if (state.view === 'files') {
      const crumb = document.createElement('div');
      crumb.className = 'crumb';
      crumb.innerHTML = '<button type="button" data-path="">仓库根目录</button>';
      let cumulative = '';
      for (const segment of state.path.split('/').filter(Boolean)) {
        cumulative = cumulative ? `${cumulative}/${segment}` : segment;
        crumb.insertAdjacentHTML('beforeend', `<span class="sep">/</span><button type="button" data-path="${esc(cumulative)}">${esc(segment)}</button>`);
      }
      crumb.addEventListener('click', (event) => {
        const button = event.target.closest('button[data-path]');
        if (button) loadTree(button.dataset.path).catch((error) => toast(error.message, true));
      });
      body.appendChild(crumb);
      if (!state.entries.length) {
        body.insertAdjacentHTML('beforeend', '<div class="empty">空目录</div>');
        return;
      }
      const list = document.createElement('div');
      list.className = 'entries';
      for (const entry of state.entries) {
        const child = `${state.path ? `${state.path}/` : ''}${entry.name}`;
        const button = document.createElement('button');
        button.type = 'button';
        button.className = `entry${state.file && state.file.path === child && !state.ref ? ' active' : ''}`;
        const count = entry.kind === 'file' ? openCount(threadsFor(state.ref, child)) : 0;
        button.innerHTML = `<span class="icon">${entry.kind === 'dir' ? '▸' : '·'}</span><span class="name">${esc(entry.name)}</span>${count ? `<span class="badge">${count}</span>` : ''}`;
        button.addEventListener('click', () => {
          if (entry.kind === 'dir') loadTree(child).catch((error) => toast(error.message, true));
          else openFile(child, state.ref).catch((error) => toast(error.message, true));
        });
        list.appendChild(button);
      }
      body.appendChild(list);
      return;
    }
    if (state.view === 'commits') {
      if (!state.commits.length) {
        body.innerHTML = '<div class="empty">没有提交</div>';
        return;
      }
      const list = document.createElement('div');
      list.className = 'commits';
      for (const commit of state.commits) {
        const button = document.createElement('button');
        button.type = 'button';
        button.className = `commit${state.ref === commit.hash ? ' active' : ''}`;
        button.innerHTML = `<span class="hash">${esc(commit.shortHash)}</span><span class="subject">${esc(commit.subject)}</span><span class="meta">${esc(commit.author)} · ${esc(relativeTime(commit.time))}</span>`;
        button.addEventListener('click', () => showCommit(commit.hash).catch((error) => toast(error.message, true)));
        list.appendChild(button);
      }
      body.appendChild(list);
      return;
    }
    if (state.view === 'threads') renderThreadList();
  }

  function renderThreadList() {
    const body = $('#side-body');
    body.innerHTML = '';
    const groups = new Map();
    for (const thread of [...state.threads].sort((a, b) => a.filePath.localeCompare(b.filePath) || a.line - b.line)) {
      if (!groups.has(thread.filePath)) groups.set(thread.filePath, []);
      groups.get(thread.filePath).push(thread);
    }
    if (!groups.size) {
      body.innerHTML = '<div class="empty">还没有评论。在文件或提交差异里点击行号即可添加。</div>';
      return;
    }
    const list = document.createElement('div');
    list.className = 'thread-list';
    for (const [filePath, threads] of groups) {
      list.insertAdjacentHTML('beforeend', `<div class="file">${esc(filePath)}</div>`);
      for (const thread of threads) list.appendChild(threadCard(thread));
    }
    body.appendChild(list);
    renderConnection();
  }

  function lineAnchorThread(line, side) {
    const threads = threadsFor(state.ref, state.file?.path).filter((thread) => (thread.side === 'old' ? 'old' : 'new') === side);
    return byLine(threads).get(line)?.[side] || [];
  }

  function renderFile() {
    const content = $('#content');
    const scrollTop = content.scrollTop;
    if (!state.file) {
      content.innerHTML = '<div class="empty">在左侧选择一个文件查看并评论</div>';
      return;
    }
    const file = state.file;
    content.innerHTML = '';
    const toolbar = document.createElement('div');
    toolbar.className = 'toolbar';
    toolbar.innerHTML = `
      <div class="path">${esc(file.path)}${file.ref ? `<span class="ref">${esc(file.ref.slice(0, 10))}</span><button type="button" data-action="back">返回工作区版本</button>` : '<span class="ref">工作区</span>'}</div>
      <span class="hint">点击行号评论一行 · Shift+点击选择多行（块级）</span>`;
    toolbar.querySelector('[data-action="back"]')?.addEventListener('click', () => openFile(file.path).catch((error) => toast(error.message, true)));
    content.appendChild(toolbar);

    if (file.binary) {
      content.insertAdjacentHTML('beforeend', '<div class="empty">二进制文件，不支持行级评论</div>');
      return;
    }
    if (file.truncated) {
      content.insertAdjacentHTML('beforeend', `<div class="empty">文件较大，仅显示前 ${(file.content.length / 1024).toFixed(0)} KB</div>`);
    }
    const lines = (file.content || '').split('\n');
    if (lines.length && lines[lines.length - 1] === '') lines.pop();
    const anchors = byLine(threadsFor(state.ref, file.path));
    const table = document.createElement('table');
    table.className = 'code';
    const body = document.createElement('tbody');
    const renderedAfter = new Set();
    const selected = state.selection;
    lines.forEach((text, index) => {
      const number = index + 1;
      const row = document.createElement('tr');
      row.className = 'line';
      row.dataset.line = String(number);
      if (selected && selected.side === 'new' && number >= selected.line && number <= selected.endLine) row.classList.add('selected');
      const here = anchors.get(number)?.new || [];
      row.innerHTML = `<td class="no${here.length ? ' has-thread' : ''}">${number}${here.length ? `<span class="count">${here.length}</span>` : ''}</td><td class="text">${esc(text) || ' '}</td>`;
      row.addEventListener('click', (event) => selectLine(number, 'new', event.shiftKey));
      body.appendChild(row);
      // 块级 / 行级评论卡片挂在锚点最后一行之后。
      const closing = here.filter((thread) => !thread.endLine || thread.endLine <= number);
      for (const thread of closing) {
        if (renderedAfter.has(thread.id)) continue;
        renderedAfter.add(thread.id);
        const tr = document.createElement('tr');
        const td = document.createElement('td');
        td.colSpan = 2;
        td.appendChild(threadCard(thread));
        tr.appendChild(td);
        body.appendChild(tr);
      }
      if (selected && selected.side === 'new' && number === selected.endLine) body.appendChild(composerRow());
    });
    table.appendChild(body);
    content.appendChild(table);
    content.scrollTop = scrollTop;
  }

  function composerRow() {
    const tr = document.createElement('tr');
    const td = document.createElement('td');
    td.colSpan = 2;
    td.appendChild(composer());
    tr.appendChild(td);
    return tr;
  }

  function composer() {
    const node = document.createElement('div');
    node.className = 'composer';
    const selected = state.selection;
    const range = selected.endLine > selected.line ? `第 ${selected.line}–${selected.endLine} 行` : `第 ${selected.line} 行`;
    const draft = state.pendingComposer && state.pendingComposer.key === composerKey() ? state.pendingComposer.text : '';
    node.innerHTML = `
      <div class="range">${range}${selected.side === 'old' ? '（旧版本一侧）' : ''}</div>
      <textarea placeholder="写下评论…（Enter 发送，Shift+Enter 换行）">${esc(draft)}</textarea>
      <div class="row"><span class="spacer"></span><button type="button" class="btn" data-action="cancel">取消</button><button type="button" class="btn primary" data-action="submit">添加评论</button></div>`;
    const textarea = node.querySelector('textarea');
    textarea.addEventListener('input', () => {
      state.pendingComposer = { key: composerKey(), text: textarea.value };
    });
    textarea.addEventListener('keydown', (event) => {
      if (event.key === 'Enter' && !event.shiftKey) {
        event.preventDefault();
        node.querySelector('[data-action="submit"]').click();
      } else if (event.key === 'Escape') {
        node.querySelector('[data-action="cancel"]').click();
      }
    });
    node.querySelector('[data-action="cancel"]').addEventListener('click', () => {
      state.selection = null;
      state.pendingComposer = null;
      renderFile();
      renderDiff();
    });
    node.querySelector('[data-action="submit"]').addEventListener('click', (event) => {
      const body = textarea.value.trim();
      if (!body) {
        textarea.focus();
        return;
      }
      event.target.disabled = true;
      const payload = {
        filePath: state.file?.path || state.diff?.currentFile,
        reference: state.ref,
        line: state.selection.line,
        endLine: state.selection.endLine > state.selection.line ? state.selection.endLine : undefined,
        side: state.selection.side,
        body,
        author: state.author,
      };
      request('POST', `/threads?${identityQuery()}`, payload)
        .then(() => {
          state.selection = null;
          state.pendingComposer = null;
          toast('评论已提交');
          return refreshThreads({ force: true });
        })
        .catch((error) => toast(error.message, true))
        .finally(() => { event.target.disabled = false; });
    });
    setTimeout(() => textarea.focus(), 0);
    return node;
  }

  function composerKey() {
    return `${state.ref}|${state.file?.path || state.diff?.currentFile}|${state.selection?.line}|${state.selection?.endLine}|${state.selection?.side}`;
  }

  function selectLine(line, side, extend) {
    if (extend && state.selection && state.selection.side === side) {
      const [start, end] = [Math.min(state.selection.line, line), Math.max(state.selection.line, line)];
      state.selection = { line: start, endLine: end, side };
    } else if (state.selection && state.selection.line === line && state.selection.endLine === line && state.selection.side === side && !extend) {
      state.selection = null;
    } else {
      state.selection = { line, endLine: line, side };
    }
    renderFile();
    renderDiff();
  }

  // ------------------------------------------------------------------ 视图：提交与差异

  async function loadCommits() {
    if (state.commits.length) return;
    const result = await request('GET', `/commits?${identityQuery()}&limit=200`);
    state.commits = result.commits || [];
    state.log = result;
  }

  async function showCommit(hash) {
    state.ref = hash;
    state.file = null;
    state.selection = null;
    const result = await request('GET', `/diff?${identityQuery()}&ref=${encodeURIComponent(hash)}`);
    state.diff = { ...result, currentFile: result.files?.[0]?.path || '' };
    state.view = 'commits';
    syncHash();
    renderTabs();
    renderSide();
    renderDiff();
    refreshThreads();
  }

  function parseHunk(hunkText) {
    const lines = hunkText.split('\n');
    const head = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(lines[0] || '');
    let oldNumber = head ? Number(head[1]) : 1;
    let newNumber = head ? Number(head[2]) : 1;
    const rows = [];
    for (const text of lines.slice(1)) {
      if (text.startsWith('\\')) continue;
      const sign = text.charAt(0);
      const body = text.slice(1);
      if (sign === '-') {
        rows.push({ sign, text: body, old: oldNumber, new: null });
        oldNumber += 1;
      } else if (sign === '+') {
        rows.push({ sign, text: body, old: null, new: newNumber });
        newNumber += 1;
      } else {
        rows.push({ sign: ' ', text: body, old: oldNumber, new: newNumber });
        oldNumber += 1;
        newNumber += 1;
      }
    }
    return rows;
  }

  function renderDiff() {
    if (state.view !== 'commits' || !state.diff) return;
    const content = $('#content');
    const scrollTop = content.scrollTop;
    const diff = state.diff;
    content.innerHTML = '';
    const toolbar = document.createElement('div');
    toolbar.className = 'toolbar';
    const commit = state.commits.find((item) => item.hash === diff.ref);
    toolbar.innerHTML = `
      <div class="path"><span class="ref">${esc(diff.ref.slice(0, 10))}</span><strong>${esc(diff.subject)}</strong>${commit ? `<span class="ref">${esc(commit.author)} · ${esc(relativeTime(commit.time))}</span>` : ''}</div>
      <span class="hint">点击 + / 空格行评论新版本 · 点击 − 行评论被删除的内容</span>`;
    content.appendChild(toolbar);
    if (!diff.files?.length) {
      content.insertAdjacentHTML('beforeend', '<div class="empty">这次提交没有文本差异</div>');
      return;
    }
    const section = document.createElement('div');
    section.className = 'section';
    for (const file of diff.files) {
      const block = document.createElement('div');
      block.className = 'file-block';
      block.dataset.path = file.path;
      const open = openCount(threadsFor(diff.ref, file.path));
      block.innerHTML = `
        <div class="head">
          <span class="status ${esc(file.status)}">${{ added: '新增', deleted: '删除', renamed: '重命名', modified: '修改' }[file.status] || esc(file.status)}</span>
          ${file.oldPath && file.status === 'renamed' ? `<span class="old">${esc(file.oldPath)}</span><span>→</span>` : ''}
          <a data-action="open">${esc(file.path)}</a>
          <span class="spacer"></span>
          ${open ? `<span class="badge">${open}</span>` : ''}
        </div>`;
      block.querySelector('[data-action="open"]').addEventListener('click', () => {
        if (file.status !== 'deleted') openFile(file.path, diff.ref).catch((error) => toast(error.message, true));
        else toast('文件已在该提交中删除，可直接对删除的行评论');
      });
      if (!file.diff) {
        block.insertAdjacentHTML('beforeend', `<div class="empty">${file.binary ? '二进制文件，不支持行级评论' : '没有文本差异'}</div>`);
      } else {
        const table = document.createElement('table');
        table.className = 'code';
        const body = document.createElement('tbody');
        const anchors = byLine(threadsFor(diff.ref, file.path));
        const selected = state.selection && (state.file?.path || state.diff.currentFile) === file.path ? state.selection : null;
        const renderedAfter = new Set();
        for (const hunk of file.diff.split(/\n(?=@@ )/)) {
          const headRow = document.createElement('tr');
          headRow.className = 'hunk';
          headRow.innerHTML = `<td class="no"></td><td class="sign"></td><td class="text">${esc(hunk.split('\n')[0])}</td>`;
          body.appendChild(headRow);
          for (const row of parseHunk(hunk)) {
            const tr = document.createElement('tr');
            tr.className = `line ${row.sign === '+' ? 'added' : row.sign === '-' ? 'removed' : 'context'}`;
            tr.dataset.line = String(row.sign === '-' ? row.old : row.new);
            const side = row.sign === '-' ? 'old' : 'new';
            const number = row.sign === '-' ? row.old : row.new;
            if (selected && selected.side === side && number >= selected.line && number <= selected.endLine) tr.classList.add('selected');
            const here = anchors.get(number)?.[side] || [];
            tr.innerHTML = `
              <td class="no${row.sign === '+' ? ' added' : row.sign === '-' ? ' removed' : ''}">${row.sign === '+' ? '' : row.old ?? ''}</td>
              <td class="no${row.sign === '+' ? ' added' : row.sign === '-' ? ' removed' : ''}">${row.new ?? ''}${here.length ? `<span class="count">${here.length}</span>` : ''}</td>
              <td class="sign">${esc(row.sign)}</td>
              <td class="text">${esc(row.text) || ' '}</td>`;
            tr.addEventListener('click', (event) => {
              state.diff.currentFile = file.path;
              state.file = null;
              selectLine(number, side, event.shiftKey);
            });
            body.appendChild(tr);
            const closing = here.filter((thread) => !thread.endLine || thread.endLine <= number);
            for (const thread of closing) {
              if (renderedAfter.has(thread.id)) continue;
              renderedAfter.add(thread.id);
              const holder = document.createElement('tr');
              const td = document.createElement('td');
              td.colSpan = 4;
              td.appendChild(threadCard(thread));
              holder.appendChild(td);
              body.appendChild(holder);
            }
            if (selected && selected.side === side && number === selected.endLine) {
              const holder = document.createElement('tr');
              const td = document.createElement('td');
              td.colSpan = 4;
              td.appendChild(composer());
              holder.appendChild(td);
              body.appendChild(holder);
            }
          }
        }
        table.appendChild(body);
        block.appendChild(table);
      }
      section.appendChild(block);
    }
    content.appendChild(section);
    content.scrollTop = scrollTop;
  }

  // ------------------------------------------------------------------ 全局

  function syncHash() {
    history.replaceState(null, '', `${location.pathname}${location.search}${state.identity ? `#${state.identity}` : ''}`);
  }

  function renderConnection() {
    const node = $('#conn');
    if (RELAYED) {
      if (!relay.socket || relay.socket.readyState !== WebSocket.OPEN) {
        node.dataset.state = 'connecting';
        node.textContent = '连接中继中…';
      } else if (relay.desktops === 0) {
        node.dataset.state = 'offline';
        node.textContent = '没有在线的桌面端';
      } else {
        node.dataset.state = 'online';
        node.textContent = `中继 · ${relay.desktops} 个桌面端在线`;
      }
    } else {
      node.dataset.state = state.online ? 'online' : 'connecting';
      node.textContent = state.online ? '桌面端直连' : '连接中…';
    }
  }

  function renderOffline(error) {
    state.online = false;
    renderConnection();
    $('#content').innerHTML = `
      <div class="offline">
        <h1>${RELAYED ? '暂时连不上桌面端' : '分享链接无效或桌面端已关闭'}</h1>
        <p>${esc(error.message)}</p>
        <p>${RELAYED
          ? '页面会自动重试。请确认发起人的 Branchline 桌面端已打开、已在「设置 → 集成」里开启 Web 审查页，并且团队令牌与本链接一致。'
          : '请向发起人确认：Branchline 仍在运行，「设置 → 集成 → Web 审查页」处于开启状态，并使用最新的分享链接访问。'}</p>
      </div>`;
  }

  async function bootstrap() {
    const authorInput = $('#author');
    authorInput.value = state.author;
    authorInput.addEventListener('input', () => {
      state.author = authorInput.value.trim();
      localStorage.setItem(AUTHOR_KEY, state.author);
    });

    $('#tabs').addEventListener('click', async (event) => {
      const button = event.target.closest('button[data-view]');
      if (!button) return;
      state.view = button.dataset.view;
      state.selection = null;
      state.pendingComposer = null;
      renderTabs();
      if (state.view === 'files') {
        if (state.file) { state.ref = ''; await openFile(state.file.path); } else { state.diff = null; state.ref = ''; await loadTree(state.path); renderFile(); }
      } else if (state.view === 'commits') {
        state.file = null;
        contentLoading();
        try {
          await loadCommits();
          renderSide();
          if (state.diff) renderDiff();
          else $('#content').innerHTML = '<div class="empty">在左侧选择一次提交查看差异</div>';
        } catch (error) {
          toast(error.message, true);
        }
      } else {
        $('#content').innerHTML = '<div class="empty">左侧列出了所有评论，可按文件定位</div>';
        renderSide();
      }
      refreshThreads();
    });

    $('#repo-select').addEventListener('change', (event) => {
      state.identity = event.target.value;
      syncHash();
      resetRepository();
    });

    if (RELAYED) relayConnect();
    try {
      const context = await request('GET', '/context');
      state.online = true;
      renderConnection();
      state.repositories = context.repositories || [];
      renderRepoSwitch();
      if (!state.identity && state.repositories.length === 1) state.identity = state.repositories[0].identity || '';
      if (!state.identity) {
        $('#content').innerHTML = '<div class="offline"><h1>请选择仓库</h1><p>分享链接没有指定仓库（#identity），请在顶部选择要审查的仓库。</p></div>';
        return;
      }
      syncHash();
      await loadTree('');
      renderFile();
      refreshThreads();
      setInterval(() => refreshThreads(), POLL_MS);
    } catch (error) {
      renderOffline(error);
      if (RELAYED) setTimeout(bootstrapOnceRelay, 4000);
    }
  }

  async function bootstrapOnceRelay() {
    if (relay.socket && relay.socket.readyState === WebSocket.OPEN && !state.online) bootstrap();
  }

  function contentLoading() {
    $('#content').innerHTML = '<div class="empty">加载中…</div>';
  }

  async function resetRepository() {
    state.commits = [];
    state.log = null;
    state.diff = null;
    state.file = null;
    state.path = '';
    state.ref = '';
    state.threads = [];
    state.threadsKey = '';
    try {
      await loadTree('');
      renderTabs();
      renderSide();
      renderFile();
      refreshThreads();
    } catch (error) {
      toast(error.message, true);
    }
  }

  function renderRepoSwitch() {
    const wrap = $('#repo-switch');
    const select = $('#repo-select');
    if (state.repositories.length <= 1) {
      wrap.hidden = true;
      if (state.repositories.length === 1) document.title = `${state.repositories[0].name} · Branchline 代码审查`;
      return;
    }
    wrap.hidden = false;
    select.innerHTML = state.repositories.map((repo) => `<option value="${esc(repo.identity || '')}"${repo.identity === state.identity ? ' selected' : ''}>${esc(repo.name)}</option>`).join('');
    select.value = state.identity;
  }

  bootstrap();
})();
