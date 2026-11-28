# GAPS.md — 与原版的已知差异与未竟事项

> 原则：功能完整优先于像素级还原。以下是诚实清单——没实现的明说，不许假装实现。

## 1. Web Push（已实现，但验证受限）

- **已实现**：完整的 RFC 8291（aes128gcm）+ RFC 8292 VAPID（ES256 JWT）发送链路：
  ECDH P-256 + HKDF 派生 + AES-128-GCM 加密 + `Authorization: vapid t=..., k=...` 头，
  404/410 自动清理订阅，fail-closed（访客缺 visitorId 不发送）。
- **限制**：本环境无真实 FCM/Mozilla autopush 端到端通道验证（订阅 endpoint 是模拟值时发送会失败但不影响主流程——与原版 `Promise.allSettled` 行为一致）。加密实现按 RFC 8291 §3.3/§3.4 编写；上线前建议用真实 VAPID 密钥对 + Chrome 订阅做一次真机验收（`VERIFY.md` 已注明）。
- TTL 固定 30 秒（原版 web-push 默认 TTL 也是 30s 量级），无紧急高优先级头。

## 2. 行为差异（有意为之，非缺失）

| 差异点 | 原版 | Rust 版 | 理由 |
|---|---|---|---|
| `DELETE /api/admin/words` 删不存在的词 | Prisma P2025 → **500** | 200（幂等删除） | 原版 500 属实现副作用；幂等更合理。前端不受影响。如需逐字节复刻可改。 |
| 审核结果文本 | — | 严格对齐 prompt 与流程 | AI 内容判定本身非确定，两边都会因模型差异而不同 |
| 分页 tie-break | Prisma cursor 纯 `createdAt desc`（同毫秒不稳定） | `createdAt desc, id desc` | 同毫秒时 Rust 版分页更稳定；单调新增场景下客户端无感 |
| `posts_list` 置顶无上限 | 同（无 take） | 同 | 一致 |
| 管理后台页面 DOM | React/Next | 手写静态 HTML/JS | 视觉规范一致（暖朱砂/宣纸白/宋体标题），非像素级复刻 |
| `notifications/stats daily` 时区 | 服务器本地时区 | 服务器本地时区（chrono::Local） | 一致 |

## 3. 已知小差异（对客户端无影响）

1. **Set-Cookie 属性顺序**：原版 `HttpOnly; SameSite=Lax; Path=/; Max-Age=...`（Next 序列化顺序略有差异），语义字段完全一致。
2. **错误 JSON 键序**：字段输出顺序不同（serde_json 按结构体序），JSON 语义等价，diff 脚本已做键排序归一。
3. **`items` 空数组 vs 缺省**：所有接口都显式输出数组，无缺省差异。
4. **`announcements.active` 输出为布尔**（SQLite integer 转换），与原版一致。
5. **Next.js 特有响应头**（如 `x-nextjs-cache` 等）Rust 版自然没有；业务头（CORS/缓存/content-type）一致。

## 4. 未移植 / 裁剪

- **Next.js 页面路由的 RSC/流式渲染**：静态 HTML + 原生 JS 替代（交付形态不同，功能等价）。
- **`src/proxy.ts` 的 matcher 范围**：原版 CORS 只覆盖 `/api/posts*` 与 `/api/uploads/*`，Rust 版一致；但 Rust 版对非公开接口不发 CORS 头（与原版行为一致）。
- **Prisma `log: ["error","warn"]`**：Rust 版用 `eprintln!` 记录等价错误，无结构化日志（部署可用 Caddy/journald 收集）。
- **安卓端 `android-app/`**：不在重写范围；公开接口字段与它消费的完全兼容（`api.ts` 用到的字段全部保留）。

## 5. 性能与部署说明

- 单二进制 ~5MB（release），rusqlite bundled SQLite，连接池 8，WAL 模式；内存占用远低于 Next.js 常驻（2G 内存机器余量大）。
- 上传/数据库卷映射与原版一致（见 docker-compose.yml）：`/app/data`（SQLite）+ `/app/public/uploads`（图片）。
- 首次启动自动建表 + 从 `words/default.json` 播种词库（表空时），已有库不触碰。
