#!/usr/bin/env node
// Branchline 评论中继（方案 B）。
//
// 职责：
//   1. 让不在同一局域网的 Branchline 桌面端按「团队令牌 + 仓库身份」互相发现，
//      并在它们之间转发与局域网完全相同的同步请求（/info、/repos/{identity}）。
//   2. 托管 Web 审查页（apps/review-web），让只有浏览器的同事通过分享链接访问，
//      页面的 API 请求经本中继转发给持有该仓库的桌面端。
//
// 鉴权：连接 / 页面都必须带团队令牌（?token=），令牌来自环境变量
//   REVIEW_HUB_TOKENS="team-a,team-b"（或 REVIEW_HUB_TOKEN=team-a）。未配置时会随机生成一个并打印。
// 协议：见 apps/desktop/src/git_review_hub.rs 文件头注释。
//
// 运行：node server.mjs   （Node ≥ 20；PORT 默认 8787）

import { WebSocketServer } from 'ws';
import http from 'node:http';
import { randomUUID } from 'node:crypto';
import { readFileSync, existsSync, statSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const PROTOCOL = 1;
const MAX_FRAME_BYTES = 64 * 1024 * 1024;
const HEARTBEAT_MS = 30_000;
const PENDING_TIMEOUT_MS = 30_000;

/**
 * 创建一个中继实例（不监听端口）。options: { port=8787, host='0.0.0.0', tokens=string[], webDir }
 * 返回 { listen(): Promise<{ port }>, close(): Promise<void>, port, server, wss, rooms, tokens }
 */
export function createHub(options = {}) {
const PORT = Number(options.port ?? process.env.PORT ?? 8787);
const HOST = options.host ?? process.env.HOST ?? '0.0.0.0';
const WEB_DIR = path.resolve(options.webDir ?? process.env.REVIEW_HUB_WEB_DIR ?? path.join(here, 'web'));
const tokens = new Set(
  (options.tokens ?? (process.env.REVIEW_HUB_TOKENS || process.env.REVIEW_HUB_TOKEN || ''))
    .toString()
    .split(',')
    .map((token) => token.trim())
    .filter(Boolean),
);
if (tokens.size === 0) {
  const generated = randomUUID().replace(/-/g, '').slice(0, 20);
  tokens.add(generated);
  console.log(`[review-hub] 未配置 REVIEW_HUB_TOKEN，本次随机团队令牌：${generated}`);
}

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
  '.ico': 'image/x-icon',
};

/** 每个团队令牌一个房间。 */
class Room {
  constructor(token) {
    this.token = token;
    /** @type {Map<WebSocket, {instanceId:string,name:string,identities:Set<string>}>} */
    this.desktops = new Map();
    /** @type {Set<WebSocket>} 只用浏览器的访客。 */
    this.webs = new Set();
    /** @type {Map<string, {origin:WebSocket|null, clientId:string, target:WebSocket, timer:NodeJS.Timeout}>} 进行中的中继请求。 */
    this.pending = new Map();
    this.nextId = 1;
  }

  peersPayload(except) {
    return [...this.desktops.entries()]
      .filter(([socket]) => socket !== except)
      .map(([, info]) => ({
        instanceId: info.instanceId,
        name: info.name,
        identities: [...info.identities],
      }));
  }

  broadcast(message, audience) {
    const text = JSON.stringify(message);
    for (const socket of audience) {
      if (socket.readyState === socket.OPEN) socket.send(text);
    }
  }

  announcePeers() {
    // 每个桌面端收到的 peers 都不含自己（桌面端按 instanceId 判断自己，但中继侧也直接剔除）。
    for (const socket of this.desktops.keys()) {
      const peers = this.peersPayload(socket);
      if (socket.readyState === socket.OPEN) socket.send(JSON.stringify({ t: 'peers', peers }));
    }
    this.broadcast({ t: 'desktops', desktops: this.peersPayload(null) }, this.webs);
  }

  desktopFor(identity) {
    for (const [socket, info] of this.desktops) {
      if (info.identities.has(identity)) return socket;
    }
    return null;
  }

  /** 根据 req 的 to / path / query 找到目标桌面端。 */
  resolveTarget(message) {
    if (typeof message.to === 'string' && message.to) {
      for (const [socket, info] of this.desktops) {
        if (info.instanceId === message.to) return socket;
      }
      return null;
    }
    const identity = identityOf(message);
    return identity ? this.desktopFor(identity) : null;
  }

  relay(origin, message, fromRole) {
    const target = this.resolveTarget(message);
    const id = `r${this.nextId++}`;
    const reply = (status, error) => {
      const body = Buffer.from(JSON.stringify({ error }), 'utf8').toString('base64');
      const response = { t: 'res', id: message.id, status, contentType: 'application/json; charset=utf-8', body };
      if (origin && origin.readyState === origin.OPEN) origin.send(JSON.stringify(response));
    };
    if (!target) {
      reply(404, '没有在线的桌面端持有该仓库');
      return;
    }
    const entry = { origin, clientId: String(message.id ?? ''), target, timer: null };
    // 目标桌面端不回应时兜底，避免 pending 条目永久堆积、发起方永远等不到回复。
    entry.timer = setTimeout(() => this.abort(id, 504, '桌面端响应超时'), PENDING_TIMEOUT_MS);
    entry.timer.unref?.();
    this.pending.set(id, entry);
    target.send(
      JSON.stringify({
        t: 'req',
        id,
        from: fromRole,
        method: message.method,
        path: message.path,
        query: message.query || {},
        headers: Array.isArray(message.headers) ? message.headers : [],
        body: typeof message.body === 'string' ? message.body : '',
      }),
    );
  }

  /** 结束一条中继请求：清掉 pending，并给原发起方回错误。 */
  abort(id, status, error) {
    const entry = this.pending.get(id);
    if (!entry) return;
    this.pending.delete(id);
    clearTimeout(entry.timer);
    if (!entry.origin || entry.origin.readyState !== entry.origin.OPEN) return;
    entry.origin.send(
      JSON.stringify({
        t: 'res',
        id: entry.clientId,
        status,
        contentType: 'application/json; charset=utf-8',
        body: Buffer.from(JSON.stringify({ error }), 'utf8').toString('base64'),
      }),
    );
  }

  /** 桌面端回的 res → 送回原发起方。只有被请求的那台桌面端能应答。 */
  deliver(message, sender) {
    const id = String(message.id);
    const entry = this.pending.get(id);
    if (!entry) return;
    if (entry.target !== sender) {
      console.warn(`[review-hub] 忽略非目标端发来的 res（id=${id}）`);
      return;
    }
    this.pending.delete(id);
    clearTimeout(entry.timer);
    const { origin, clientId } = entry;
    if (!origin || origin.readyState !== origin.OPEN) return;
    origin.send(
      JSON.stringify({
        t: 'res',
        id: clientId,
        status: Number(message.status) || 502,
        contentType: message.contentType || 'application/json; charset=utf-8',
        body: message.body || '',
      }),
    );
  }
}

const rooms = new Map();

function identityOf(message) {
  const match = /\/repos\/([A-Za-z0-9]+)/.exec(String(message.path || ''));
  if (match) return match[1];
  const query = message.query || {};
  return typeof query.identity === 'string' && query.identity ? query.identity : null;
}

function roomFor(token) {
  if (!rooms.has(token)) rooms.set(token, new Room(token));
  return rooms.get(token);
}

// ---------------------------------------------------------------- HTTP：健康检查 + 托管 Web 页面

function serveStatic(req, res, url) {
  let relative;
  try {
    relative = decodeURIComponent(url.pathname.replace(/^\/review\/?/, '')) || 'index.html';
  } catch {
    res.writeHead(400, { 'content-type': 'text/plain; charset=utf-8' });
    res.end('bad request');
    return;
  }
  const file = path.resolve(WEB_DIR, relative === '' ? 'index.html' : relative);
  if (!file.startsWith(WEB_DIR + path.sep) && file !== path.join(WEB_DIR, 'index.html')) {
    res.writeHead(403);
    res.end('forbidden');
    return;
  }
  const target = existsSync(file) && statSync(file).isDirectory() ? path.join(file, 'index.html') : file;
  if (!existsSync(target)) {
    res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' });
    res.end('not found');
    return;
  }
  const body = readFileSync(target);
  res.writeHead(200, {
    'content-type': MIME[path.extname(target).toLowerCase()] || 'application/octet-stream',
    'cache-control': 'no-cache',
  });
  res.end(body);
}

const server = http.createServer((req, res) => {
  try {
    const url = new URL(req.url || '/', 'http://localhost');
    if (url.pathname === '/healthz') {
      res.writeHead(200, { 'content-type': 'application/json; charset=utf-8' });
      res.end(
        JSON.stringify({
          app: 'branchline-review-hub',
          protocol: PROTOCOL,
          rooms: [...rooms.values()].map((room) => ({
            desktops: room.desktops.size,
            webs: room.webs.size,
          })),
        }),
      );
      return;
    }
    if (url.pathname === '/review' || url.pathname === '/' || url.pathname.startsWith('/review/')) {
      serveStatic(req, res, url);
      return;
    }
    res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' });
    res.end('not found');
  } catch (error) {
    // 任何未预期的异常都不能带走整个中继进程。
    console.error(`[review-hub] 处理 HTTP 请求失败：${error?.message ?? error}`);
    if (!res.headersSent) res.writeHead(500, { 'content-type': 'text/plain; charset=utf-8' });
    res.end('internal error');
  }
});

// ---------------------------------------------------------------- WebSocket：桌面端 + 浏览器访客

const wss = new WebSocketServer({ noServer: true, maxPayload: MAX_FRAME_BYTES });

server.on('upgrade', (req, socket, head) => {
  // 握手阶段的裸 socket 同样可能 emit('error')，没有监听会打死进程。
  socket.on('error', () => {});
  const url = new URL(req.url || '/', 'http://localhost');
  if (url.pathname !== '/hub') {
    socket.write('HTTP/1.1 404 Not Found\r\n\r\n');
    socket.destroy();
    return;
  }
  const token = url.searchParams.get('token') || '';
  if (!tokens.has(token)) {
    socket.write('HTTP/1.1 401 Unauthorized\r\n\r\n');
    socket.destroy();
    return;
  }
  const role = url.searchParams.get('role') === 'web' ? 'web' : 'desktop';
  wss.handleUpgrade(req, socket, head, (ws) => {
    ws.room = roomFor(token);
    ws.role = role;
    ws.isAlive = true;
    wss.emit('connection', ws, req);
  });
});

wss.on('connection', (socket) => {
  // ws 在帧解析失败（如客户端未掩码）时会在 socket 上 emit('error')；没有监听就会打死进程。
  socket.on('error', (error) => {
    console.warn(`[review-hub] WebSocket 连接异常：${error?.message ?? error}`);
  });
  const room = socket.room;
  if (socket.role === 'web') {
    room.webs.add(socket);
    room.broadcast({ t: 'desktops', desktops: room.peersPayload(null) }, [socket]);
  }

  socket.on('pong', () => {
    socket.isAlive = true;
  });

  socket.on('message', (raw) => {
    if (socket.role === 'web') onWebMessage(socket, raw);
    else onDesktopMessage(socket, raw);
  });

  socket.on('close', () => {
    if (socket.role === 'web') {
      room.webs.delete(socket);
    } else if (room.desktops.delete(socket)) {
      room.announcePeers();
    }
    // 任一端断开都要结掉相关 pending，否则发起方永远等不到回复。
    for (const id of [...room.pending.keys()]) {
      const entry = room.pending.get(id);
      if (entry.origin === socket || entry.target === socket) {
        room.abort(id, 502, '对端连接已断开');
      }
    }
  });
});

function parse(raw) {
  try {
    return JSON.parse(raw.toString());
  } catch {
    return null;
  }
}

function onDesktopMessage(socket, raw) {
  const room = socket.room;
  const message = parse(raw);
  if (!message) return;
  // 桌面端连接后的第一条消息必须是 hello，之后才登记到房间并允许转发。
  if (message.t !== 'hello' && !room.desktops.has(socket)) {
    socket.send(JSON.stringify({ t: 'error', message: '请先发送 hello' }));
    return;
  }
  if (message.t === 'hello') {
    if (Number(message.protocol) !== PROTOCOL) {
      socket.send(JSON.stringify({ t: 'error', message: `协议版本不匹配（中继 ${PROTOCOL}，客户端 ${message.protocol}）` }));
      return;
    }
    const instanceId = String(message.instanceId || '');
    if (!instanceId) return;
    const identities = new Set();
    for (const repo of Array.isArray(message.repositories) ? message.repositories : []) {
      if (typeof repo?.identity === 'string' && repo.identity) identities.add(repo.identity);
      for (const id of Array.isArray(repo?.identities) ? repo.identities : []) {
        if (typeof id === 'string' && id) identities.add(id);
      }
    }
    const existed = room.desktops.has(socket);
    room.desktops.set(socket, { instanceId, name: String(message.name || ''), identities });
    if (!existed) {
      socket.send(JSON.stringify({ t: 'welcome', hub: 'branchline-review-hub', protocol: PROTOCOL }));
      console.log(`[review-hub] 桌面端上线 ${instanceId.slice(0, 8)}（${identities.size} 个仓库身份）`);
    }
    room.announcePeers();
    return;
  }
  if (message.t === 'req') {
    room.relay(socket, message, 'desktop');
    return;
  }
  if (message.t === 'res') {
    room.deliver(message, socket);
  }
}

function onWebMessage(socket, raw) {
  const room = socket.room;
  const message = parse(raw);
  if (!message) return;
  if (message.t === 'req') {
    room.relay(socket, message, 'web');
    return;
  }
  if (message.t === 'ping') {
    socket.send(JSON.stringify({ t: 'pong' }));
  }
}

// ---------------------------------------------------------------- 心跳

const heartbeat = setInterval(() => {
  for (const socket of wss.clients) {
    if (socket.isAlive === false) {
      socket.terminate();
      continue;
    }
    socket.isAlive = false;
    socket.ping();
  }
}, HEARTBEAT_MS);
wss.on('close', () => clearInterval(heartbeat));

let listening = false;
return {
  get port() { return PORT; },
  get listening() { return listening; },
  tokens,
  rooms,
  server,
  wss,
  listen() {
    return new Promise((resolve, reject) => {
      server.once('error', reject);
      server.listen(PORT, HOST, () => {
        listening = true;
        const address = server.address();
        const actual = typeof address === 'object' && address ? address.port : PORT;
        console.log(`[review-hub] 监听 ws://${HOST}:${actual}/hub  （Web 页面 http://${HOST}:${actual}/review/?token=<团队令牌>）`);
        if (!existsSync(path.join(WEB_DIR, 'index.html'))) {
          console.warn(`[review-hub] 未找到 Web 页面目录 ${WEB_DIR}；请把 apps/review-web 复制到 server/review-hub/web 或设置 REVIEW_HUB_WEB_DIR`);
        }
        resolve({ port: actual });
      });
    });
  },
  close() {
    return new Promise((resolve) => {
      clearInterval(heartbeat);
      for (const room of rooms.values()) {
        for (const entry of room.pending.values()) clearTimeout(entry.timer);
        room.pending.clear();
        for (const socket of [...room.desktops.keys(), ...room.webs]) socket.terminate();
      }
      let settled = false;
      const done = () => {
        if (!settled) { settled = true; resolve(); }
      };
      // WebSocket 底层 socket 挂在 http server 上；closeAllConnections 保证 server.close 的回调一定会触发。
      if (typeof server.closeAllConnections === 'function') {
        wss.close(() => {
          server.close(() => done());
          server.closeAllConnections();
        });
        // 兜底：ws 版本差异导致回调不触发时也不要挂住进程。
        setTimeout(done, 500).unref();
      } else {
        wss.close(() => server.close(() => done()));
        setTimeout(done, 500).unref();
      }
    });
  },
};
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const hub = createHub();
  hub.listen().catch((error) => {
    console.error(`[review-hub] 启动失败：${error.message}`);
    process.exit(1);
  });
  const shutdown = () => { hub.close().finally(() => process.exit(0)); };
  process.on('SIGINT', shutdown);
  process.on('SIGTERM', shutdown);
}
