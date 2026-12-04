// 中继服务端协议测试：node --test（package.json 的 npm test）。
import { test, before, after, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import http from 'node:http';
import net from 'node:net';
import { randomBytes } from 'node:crypto';
import { WebSocket } from 'ws';
import { createHub } from './server.mjs';

const TOKEN = 'team-a';
const OTHER = 'team-b';

let hub;
let port;
let webDir;
const clients = [];

before(async () => {
  webDir = mkdtempSync(path.join(tmpdir(), 'review-hub-web-'));
  writeFileSync(path.join(webDir, 'index.html'), '<!doctype html><title>review</title>');
  hub = createHub({ port: 0, host: '127.0.0.1', tokens: [TOKEN, OTHER], webDir });
  ({ port } = await hub.listen());
});

afterEach(async () => {
  await Promise.all(clients.splice(0).map((client) => client.close().catch(() => {})));
});

after(async () => {
  await hub.close();
  rmSync(webDir, { recursive: true, force: true });
});

function openClient(role, token = TOKEN) {
  const url = `ws://127.0.0.1:${port}/hub?token=${encodeURIComponent(token)}&role=${role}`;
  const socket = new WebSocket(url);
  const inbox = [];
  const waiters = [];
  socket.on('message', (raw) => {
    const message = JSON.parse(raw.toString());
    const index = waiters.findIndex((waiter) => waiter.predicate(message));
    if (index !== -1) {
      const [waiter] = waiters.splice(index, 1);
      clearTimeout(waiter.timer);
      waiter.resolve(message);
    } else {
      inbox.push(message);
    }
  });
  const opened = new Promise((resolve, reject) => {
    socket.once('open', resolve);
    socket.once('error', reject);
  });
  const client = {
    socket,
    opened,
    send: (message) => socket.send(JSON.stringify(message)),
    /** 取下一条匹配的消息；超时则拒绝。 */
    next(predicate = () => true, timeoutMs = 3000) {
      const index = inbox.findIndex(predicate);
      if (index !== -1) return Promise.resolve(inbox.splice(index, 1)[0]);
      return new Promise((resolve, reject) => {
        const waiter = {
          predicate,
          resolve,
          timer: setTimeout(() => {
            waiters.splice(waiters.indexOf(waiter), 1);
            reject(new Error('等待消息超时'));
          }, timeoutMs),
        };
        waiters.push(waiter);
      });
    },
    close: () => new Promise((resolve) => {
      let done = false;
      const finish = () => { if (!done) { done = true; resolve(); } };
      socket.once('close', finish);
      socket.close();
      setTimeout(() => { try { socket.terminate(); } catch {} setTimeout(finish, 50).unref(); }, 300).unref();
    }),
  };
  clients.push(client);
  return client;
}

function hello(instanceId, identity) {
  return {
    t: 'hello',
    role: 'desktop',
    protocol: 1,
    instanceId,
    name: instanceId.toUpperCase(),
    repositories: [{ identity, identities: [identity], name: 'repo' }],
  };
}

function decode(frame) {
  return JSON.parse(Buffer.from(frame.body || '', 'base64').toString('utf8'));
}

function httpGet(target) {
  return new Promise((resolve, reject) => {
    http.get(`http://127.0.0.1:${port}${target}`, (res) => {
      let body = '';
      res.on('data', (chunk) => (body += chunk));
      res.on('end', () => resolve({ status: res.statusCode, body }));
    }).on('error', reject);
  });
}

test('令牌错误或缺失的连接被拒绝', async () => {
  for (const query of ['role=desktop', `token=wrong&role=desktop`]) {
    const socket = new WebSocket(`ws://127.0.0.1:${port}/hub?${query}`);
    const outcome = await new Promise((resolve) => {
      socket.once('error', (error) => resolve('error:' + error.message));
      socket.once('open', () => resolve('open'));
    });
    assert.match(outcome, /^error:.*401/);
  }
});

test('健康检查与托管的 Web 页面', async () => {
  const health = await new Promise((resolve, reject) => {
    http.get(`http://127.0.0.1:${port}/healthz`, (res) => {
      let body = '';
      res.on('data', (chunk) => (body += chunk));
      res.on('end', () => resolve({ status: res.statusCode, body: JSON.parse(body) }));
    }).on('error', reject);
  });
  assert.equal(health.status, 200);
  assert.equal(health.body.app, 'branchline-review-hub');
  assert.equal(health.body.protocol, 1);

  const page = await new Promise((resolve, reject) => {
    http.get(`http://127.0.0.1:${port}/review/?token=${TOKEN}`, (res) => {
      let body = '';
      res.on('data', (chunk) => (body += chunk));
      res.on('end', () => resolve({ status: res.statusCode, body }));
    }).on('error', reject);
  });
  assert.equal(page.status, 200);
  assert.match(page.body, /<title>review<\/title>/);
});

test('同一团队的两个桌面端互相发现，并经中继往返同步请求', async () => {
  process._rawStdout ??= process.stdout;
  const alice = openClient('desktop');
  const bob = openClient('desktop');
  await Promise.all([alice.opened, bob.opened]);
  alice.send(hello('alice', 'a1'));
  await alice.next((message) => message.t === 'welcome');
  bob.send(hello('bob', 'b2'));
  // alice 看到 bob，bob 看到 alice
  const alicePeers = await alice.next((message) => message.t === 'peers' && message.peers.some((peer) => peer.instanceId === 'bob'));
  assert.deepEqual(alicePeers.peers.map((peer) => peer.instanceId), ['bob']);
  const bobPeers = await bob.next((message) => message.t === 'peers' && message.peers.some((peer) => peer.instanceId === 'alice'));
  assert.ok(bobPeers.peers.some((peer) => peer.instanceId === 'alice'));

  // alice → bob：/info
  alice.send({ t: 'req', id: 'q1', to: 'bob', method: 'GET', path: '/branchline/review/v1/info', query: {}, headers: [], body: '' });
  const relayed = await bob.next((message) => message.t === 'req');
  assert.equal(relayed.from, 'desktop');
  assert.equal(relayed.path, '/branchline/review/v1/info');
  bob.send({ t: 'res', id: relayed.id, status: 200, contentType: 'application/json', body: Buffer.from('{"instanceId":"bob"}').toString('base64') });
  const answer = await alice.next((message) => message.t === 'res' && message.id === 'q1');
  assert.equal(answer.status, 200);
  assert.deepEqual(decode(answer), { instanceId: 'bob' });
  await Promise.all([alice.close(), bob.close()]);
});

test('桌面端未 hello 前发送的请求被拒绝', async () => {
  const rogue = openClient('desktop');
  await rogue.opened;
  rogue.send({ t: 'req', id: 'x', method: 'GET', path: '/branchline/review/v1/info', query: {}, headers: [], body: '' });
  const reply = await rogue.next((message) => message.t === 'error');
  assert.match(reply.message, /hello/);
  await rogue.close();
});

test('浏览器访客的请求按仓库身份转给持有它的桌面端，回复原路返回', async () => {
  const desktop = openClient('desktop');
  await desktop.opened;
  desktop.send(hello('desk', 'c3'));
  await desktop.next((message) => message.t === 'welcome');

  const web = openClient('web');
  await web.opened;
  const listed = await web.next((message) => message.t === 'desktops');
  assert.equal(listed.desktops[0].instanceId, 'desk');

  web.send({
    t: 'req',
    id: 'w1',
    method: 'POST',
    path: '/branchline/review/web/api/threads',
    query: { identity: 'c3' },
    headers: [['X-Branchline-Token', 'page-token']],
    body: Buffer.from(JSON.stringify({ body: 'hi' })).toString('base64'),
  });
  const relayed = await desktop.next((message) => message.t === 'req');
  assert.equal(relayed.from, 'web');
  assert.equal(relayed.query.identity, 'c3');
  assert.deepEqual(relayed.headers, [['X-Branchline-Token', 'page-token']]);
  desktop.send({ t: 'res', id: relayed.id, status: 201, contentType: 'application/json', body: Buffer.from('{"id":"t1"}').toString('base64') });
  const answer = await web.next((message) => message.t === 'res' && message.id === 'w1');
  assert.equal(answer.status, 201);
  assert.deepEqual(decode(answer), { id: 't1' });

  await Promise.all([desktop.close(), web.close()]);
});

test('不同团队令牌彼此隔离；没有在线桌面端时返回 404', async () => {
  const desktop = openClient('desktop', TOKEN);
  await desktop.opened;
  desktop.send(hello('desk', 'd4'));
  await desktop.next((message) => message.t === 'welcome');

  const stranger = openClient('web', OTHER);
  await stranger.opened;
  stranger.send({ t: 'req', id: 's1', method: 'GET', path: '/branchline/review/web/api/context', query: { identity: 'd4' }, headers: [], body: '' });
  const reply = await stranger.next((message) => message.t === 'res' && message.id === 's1');
  assert.equal(reply.status, 404);
  assert.match(decode(reply).error, /桌面端/);

  const nobody = openClient('web', TOKEN);
  await nobody.opened;
  nobody.send({ t: 'req', id: 'n1', method: 'GET', path: '/branchline/review/web/api/context', query: { identity: 'missing' }, headers: [], body: '' });
  const missing = await nobody.next((message) => message.t === 'res' && message.id === 'n1');
  assert.equal(missing.status, 404);

  await Promise.all([desktop.close(), stranger.close(), nobody.close()]);
});

test('桌面端下线后， peers 列表随之更新', async () => {
  const alice = openClient('desktop');
  const bob = openClient('desktop');
  await Promise.all([alice.opened, bob.opened]);
  alice.send(hello('alice', 'a1'));
  bob.send(hello('bob', 'b2'));
  // bob 下线前最后一条 peers 一定包含 alice
  await bob.next((message) => message.t === 'peers' && message.peers.some((peer) => peer.instanceId === 'alice'));
  await alice.close();
  const updated = await bob.next((message) => message.t === 'peers' && message.peers.length === 0);
  assert.deepEqual(updated.peers, []);
  await bob.close();
});

test('畸形 URL 返回 400 且中继进程存活', async () => {
  const malformed = await httpGet('/review/%E0%A4%A');
  assert.equal(malformed.status, 400);
  const health = await httpGet('/healthz');
  assert.equal(health.status, 200);
  const page = await httpGet(`/review/?token=${TOKEN}`);
  assert.equal(page.status, 200);
});

test('非法 WebSocket 帧不会打死中继进程', async () => {
  const raw = net.connect(port, '127.0.0.1');
  await new Promise((resolve, reject) => {
    raw.once('connect', resolve);
    raw.once('error', reject);
  });
  raw.write(
    `GET /hub?token=${TOKEN}&role=desktop HTTP/1.1\r\n` +
      `Host: 127.0.0.1:${port}\r\n` +
      'Upgrade: websocket\r\n' +
      'Connection: Upgrade\r\n' +
      `Sec-WebSocket-Key: ${randomBytes(16).toString('base64')}\r\n` +
      'Sec-WebSocket-Version: 13\r\n\r\n',
  );
  const handshake = await new Promise((resolve) => raw.once('data', (chunk) => resolve(chunk.toString('utf8'))));
  assert.match(handshake, /^HTTP\/1\.1 101/);
  // 未掩码的文本帧：ws 会在 socket 上 emit('error')，中继必须只关这一条连接。
  raw.write(Buffer.from([0x81, 0x02, 0x68, 0x69]));
  await new Promise((resolve) => {
    raw.once('close', resolve);
    setTimeout(resolve, 1000).unref();
  });
  raw.destroy();

  const health = await httpGet('/healthz');
  assert.equal(health.status, 200);
  const client = openClient('desktop');
  await client.opened;
  client.send(hello('after-crash', 'h9'));
  await client.next((message) => message.t === 'welcome');
  await client.close();
});

test('静态托管拒绝目录穿越', async () => {
  const traversal = await httpGet('/review/..%2F..%2Fpackage.json');
  assert.equal(traversal.status, 403);
  assert.doesNotMatch(traversal.body, /"name"/);
  const encoded = await httpGet('/review/%2e%2e/%2e%2e/server.mjs');
  assert.notEqual(encoded.status, 200);
  assert.doesNotMatch(encoded.body, /createHub/);
});

test('请求按路径中的 /repos/<identity> 路由', async () => {
  const desktop = openClient('desktop');
  await desktop.opened;
  desktop.send(hello('holder', 'i10'));
  await desktop.next((message) => message.t === 'welcome');

  const web = openClient('web');
  await web.opened;
  await web.next((message) => message.t === 'desktops');
  web.send({
    t: 'req',
    id: 'r10',
    method: 'GET',
    path: '/branchline/review/v1/repos/i10/threads',
    query: {},
    headers: [],
    body: '',
  });
  const relayed = await desktop.next((message) => message.t === 'req');
  assert.equal(relayed.path, '/branchline/review/v1/repos/i10/threads');
  await Promise.all([desktop.close(), web.close()]);
});

test('目标桌面端下线时发起方收到 502，而不是无限等待', async () => {
  const desktop = openClient('desktop');
  await desktop.opened;
  desktop.send(hello('target', 'j11'));
  await desktop.next((message) => message.t === 'welcome');

  const web = openClient('web');
  await web.opened;
  await web.next((message) => message.t === 'desktops');
  web.send({
    t: 'req',
    id: 'p11',
    method: 'GET',
    path: '/branchline/review/v1/repos/j11/threads',
    query: {},
    headers: [],
    body: '',
  });
  await desktop.next((message) => message.t === 'req');
  await desktop.close();

  const failed = await web.next((message) => message.t === 'res' && message.id === 'p11');
  assert.equal(failed.status, 502);
  assert.match(decode(failed).error, /断开/);
  assert.equal(hub.rooms.get(TOKEN).pending.size, 0);
  await web.close();
});

test('非目标端伪造的 res 不会打断进行中的请求', async () => {
  const alice = openClient('desktop');
  const bob = openClient('desktop');
  const eve = openClient('desktop');
  await Promise.all([alice.opened, bob.opened, eve.opened]);
  alice.send(hello('alice', 'k12'));
  await alice.next((message) => message.t === 'welcome');
  bob.send(hello('bob', 'k13'));
  await bob.next((message) => message.t === 'welcome');
  eve.send(hello('eve', 'k14'));
  await eve.next((message) => message.t === 'welcome');

  alice.send({ t: 'req', id: 'q12', to: 'bob', method: 'GET', path: '/branchline/review/v1/info', query: {}, headers: [], body: '' });
  const relayed = await bob.next((message) => message.t === 'req');
  eve.send({ t: 'res', id: relayed.id, status: 200, contentType: 'application/json', body: Buffer.from('{"instanceId":"eve"}').toString('base64') });
  bob.send({ t: 'res', id: relayed.id, status: 200, contentType: 'application/json', body: Buffer.from('{"instanceId":"bob"}').toString('base64') });

  const answer = await alice.next((message) => message.t === 'res' && message.id === 'q12');
  assert.deepEqual(decode(answer), { instanceId: 'bob' });
  await Promise.all([alice.close(), bob.close(), eve.close()]);
});

test('协议版本不匹配的 hello 被拒绝', async () => {
  const client = openClient('desktop');
  await client.opened;
  client.send({ ...hello('outdated', 'l15'), protocol: 2 });
  const reply = await client.next((message) => message.t === 'error');
  assert.match(reply.message, /协议版本不匹配/);
  await client.close();
});

test('close() 可重复调用', async () => {
  await hub.close();
  await hub.close();
});
