// 把桌面端内嵌的 Web 审查页（apps/review-web）复制到 server/review-hub/web，供中继托管。
// 只复制页面本体：源目录里还有测试与 npm 产物（app.test.mjs / package.json / package-lock.json /
// node_modules），整目录复制会把 jsdom 依赖树一起塞进 web/，再被 Dockerfile 的 `COPY web ./web`
// 打进镜像（.dockerignore 的 node_modules 只匹配构建上下文顶层）。
import { cpSync, rmSync, existsSync, mkdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ASSETS = ['index.html', 'app.js', 'app.css'];
const here = path.dirname(fileURLToPath(import.meta.url));
const source = path.resolve(here, '../../apps/review-web');
const target = path.join(here, 'web');
const missing = ASSETS.filter((name) => !existsSync(path.join(source, name)));
if (missing.length) {
  console.error(`[sync-web] ${source} 缺少 ${missing.join(' / ')}`);
  process.exit(1);
}
rmSync(target, { recursive: true, force: true });
mkdirSync(target, { recursive: true });
for (const name of ASSETS) cpSync(path.join(source, name), path.join(target, name));
console.log(`[sync-web] ${source} → ${target}`);
