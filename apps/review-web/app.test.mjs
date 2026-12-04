// Web 审查页冒烟测试：node --test（package.json 的 npm test）。
// 覆盖 B7（轮询重绘不能丢回复输入）与 B8（差异视图旧侧行号）。
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { JSDOM } from 'jsdom';

const here = path.dirname(fileURLToPath(import.meta.url));
const html = readFileSync(path.join(here, 'index.html'), 'utf8');
const source = readFileSync(path.join(here, 'app.js'), 'utf8');

const IDENTITY = 'repo1';

function makeThread(id, overrides = {}) {
  const now = new Date().toISOString();
  return {
    id,
    filePath: 'a.txt',
    reference: '',
    line: 3,
    endLine: 3,
    side: 'new',
    resolved: false,
    createdAt: now,
    comments: [{ author: 'alice', body: `评论 ${id}`, createdAt: now }],
    ...overrides,
  };
}

const DIFF = {
  ref: 'abc123',
  subject: '调整上下文',
  files: [
    {
      path: 'a.txt',
      status: 'modified',
      diff: '@@ -12,3 +12,4 @@\n 上下文\n-被删除\n+新增\n 结尾',
    },
  ],
};

function json(status, value) {
  const text = JSON.stringify(value);
  return { status, ok: status >= 200 && status < 300, text: async () => text };
}

/** 起一个页面；server 字段可在测试里改，模拟对端数据变化。 */
function openPage() {
  const server = {
    threads: [makeThread('t1')],
    diff: DIFF,
    commits: [{ hash: 'abc123', shortHash: 'abc123', subject: '调整上下文', author: 'alice', time: Math.floor(Date.now() / 1000) }],
  };
  const dom = new JSDOM(html, {
    url: `http://desktop.local/branchline/review/web/?token=abc#${IDENTITY}`,
    runScripts: 'outside-only',
  });
  const { window } = dom;
  const calls = [];
  let poll = null;

  window.setInterval = (fn) => {
    poll = fn;
    return 1;
  };
  window.clearInterval = () => {};
  window.confirm = () => true;
  window.fetch = async (input, init = {}) => {
    const url = new URL(String(input), 'http://desktop.local');
    const route = url.pathname.replace('/branchline/review/web/api', '');
    const method = (init.method || 'GET').toUpperCase();
    calls.push(`${method} ${route}`);
    if (route === '/context') return json(200, { repositories: [{ identity: IDENTITY, name: 'Repo One' }] });
    if (route === '/tree') return json(200, { entries: [] });
    if (route === '/threads') return json(200, server.threads);
    if (route === '/commits') return json(200, { commits: server.commits });
    if (route === '/diff') return json(200, server.diff);
    const comment = /^\/threads\/([^/]+)\/comments$/.exec(route);
    if (method === 'POST' && comment) {
      const payload = JSON.parse(init.body || '{}');
      const target = server.threads.find((thread) => thread.id === comment[1]);
      target?.comments.push({ author: payload.author || '匿名', body: payload.body, createdAt: new Date().toISOString() });
      return json(201, { id: `c-${comment[1]}` });
    }
    return json(404, { error: `未预期的请求 ${method} ${route}` });
  };

  window.eval(source);

  const document = window.document;
  const tick = () => new Promise((resolve) => setTimeout(resolve, 0));
  async function waitFor(predicate, label) {
    for (let index = 0; index < 200; index += 1) {
      if (predicate()) return;
      await tick();
    }
    throw new Error(`等待超时：${label}`);
  }
  const click = (node) => node.dispatchEvent(new window.MouseEvent('click', { bubbles: true }));
  const cards = () => [...document.querySelectorAll('.thread[data-thread-id]')];
  const replyBox = (id) => document.querySelector(`.thread[data-thread-id="${id}"] .reply textarea`);
  /** 手动触发一次轮询。 */
  const pollOnce = async () => {
    poll();
    await waitFor(() => true, 'poll');
    await tick();
  };

  return { window, document, server, calls, waitFor, click, cards, replyBox, pollOnce };
}

async function ready(page) {
  await page.waitFor(() => page.document.querySelector('#conn')?.dataset.state === 'online', '首屏加载');
}

async function openThreadsView(page) {
  page.click(page.document.querySelector('button[data-view="threads"]'));
  await page.waitFor(() => page.cards().length > 0, '评论列表');
  // 切换视图后的第一次刷新只记录视图签名，再轮询一次才重绘。
  await page.pollOnce();
}

test('线程数据没变时轮询不重绘，回复草稿与节点都还在', async () => {
  const page = openPage();
  await ready(page);
  await openThreadsView(page);

  const textarea = page.replyBox('t1');
  textarea.value = '还没提交的回复';
  textarea.dispatchEvent(new page.window.Event('input', { bubbles: true }));

  await page.pollOnce();

  assert.equal(page.replyBox('t1'), textarea, '节点被重建了');
  assert.equal(textarea.value, '还没提交的回复');
});

test('对端数据变化时，正在输入则推迟重绘；失焦后重绘且草稿不丢', async () => {
  const page = openPage();
  await ready(page);
  await openThreadsView(page);

  const textarea = page.replyBox('t1');
  textarea.value = '草稿';
  textarea.dispatchEvent(new page.window.Event('input', { bubbles: true }));
  page.click(page.document.querySelector('.thread[data-thread-id="t1"] button[data-action="toggle-reply"]'));
  textarea.focus();

  page.server.threads = [makeThread('t1'), makeThread('t2')];
  await page.pollOnce();
  assert.equal(page.cards().length, 1, '正在输入时不应重绘');
  assert.equal(page.replyBox('t1'), textarea);

  textarea.blur();
  await page.pollOnce();

  assert.equal(page.cards().length, 2, '失焦后应重绘出新的评论');
  assert.equal(page.replyBox('t1').value, '草稿', '重绘后草稿丢了');
  assert.ok(
    page.document.querySelector('.thread[data-thread-id="t1"] .reply').classList.contains('open'),
    '重绘后回复框被收起了',
  );
});

test('提交回复后强制重绘，草稿被清掉', async () => {
  const page = openPage();
  await ready(page);
  await openThreadsView(page);

  const textarea = page.replyBox('t1');
  textarea.value = '已提交的回复';
  textarea.dispatchEvent(new page.window.Event('input', { bubbles: true }));
  page.click(page.document.querySelector('.thread[data-thread-id="t1"] button[data-action="reply"]'));

  await page.waitFor(() => page.calls.some((call) => call === 'POST /threads/t1/comments'), '回复请求');
  await page.waitFor(() => page.replyBox('t1')?.value === '', '草稿清空');
  assert.equal(page.cards().length, 1);
});

test('差异视图旧侧行号只输出一次', async () => {
  const page = openPage();
  await ready(page);

  page.click(page.document.querySelector('button[data-view="commits"]'));
  await page.waitFor(() => page.document.querySelector('.commits .commit'), '提交列表');
  page.click(page.document.querySelector('.commits .commit'));
  await page.waitFor(() => page.document.querySelectorAll('table.code tr.line').length > 0, '差异行');

  const rows = [...page.document.querySelectorAll('table.code tr.line')].map((tr) => {
    const cells = tr.querySelectorAll('td');
    return { sign: cells[2].textContent, old: cells[0].textContent, new: cells[1].textContent };
  });
  assert.deepEqual(rows, [
    { sign: ' ', old: '12', new: '12' },
    { sign: '-', old: '13', new: '' },
    { sign: '+', old: '', new: '13' },
    { sign: ' ', old: '14', new: '14' },
  ]);
});
