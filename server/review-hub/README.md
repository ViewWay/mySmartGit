# Branchline 评论中继（review-hub）

让不在同一局域网的同事共享同一仓库的**行级 / 块级代码评论**，并为只有浏览器的同事托管 **Web 审查页**。

```
桌面端 A ──wss://HOST/hub?token=TEAM&role=desktop──┐
桌面端 B ──wss://HOST/hub?token=TEAM&role=desktop──┼── review-hub ── 托管 /review/（静态页）
浏览器  ──wss://HOST/hub?token=TEAM&role=web ───────┘        │
                                                         转发 API 请求给持有仓库的桌面端
```

- 桌面端之间：中继只做「按团队令牌分房间 + 按仓库身份路由」的转发，同步协议与局域网完全一致
  （`GET /branchline/review/v1/info`、`POST /branchline/review/v1/repos/{identity}`），评论仍保存在各自的桌面端。
- 浏览器访客：打开分享链接 `https://HOST/review/?token=TEAM#<仓库身份>`，页面经中继把
  `GET/POST /branchline/review/web/api/*` 转给任一在线且持有该仓库的桌面端；没有桌面端在线时页面提示离线。

## 运行

```bash
cd server/review-hub
npm install
npm run build            # 复制 apps/review-web → web/
REVIEW_HUB_TOKEN=你的团队令牌 npm start      # 默认 0.0.0.0:8787；未配置令牌时会随机生成并打印
```

多个团队共用一个中继：`REVIEW_HUB_TOKENS=team-a,team-b`。

### Docker

```bash
npm run build
docker build -t branchline-review-hub .
docker run -d --name review-hub -p 8787:8787 -e REVIEW_HUB_TOKEN=你的团队令牌 branchline-review-hub
```

### HTTPS（wss 必需）

浏览器页面与桌面端的 `wss://` 都需要证书。最省事的是 Caddy：

```
hub.example.com {
    reverse_proxy 127.0.0.1:8787
}
```

桌面端填写中继地址 `wss://hub.example.com/hub`，团队令牌与服务器一致即可。

## 测试

```bash
npm test     # 中继单测（node --test）
```

仓库根另有 `pnpm test:review-hub` 与 `pnpm test:review-web`；中继与 Web 审查页都由 npm 独立管理
（不在 pnpm workspace 内），首次运行需在各自目录 `npm ci`。

## 健康检查

`GET /healthz` → `{"app":"branchline-review-hub","protocol":1,"rooms":[...]}`

## 协议

见 `apps/desktop/src/git_review_hub.rs` 文件头注释。
