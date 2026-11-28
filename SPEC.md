# SPEC.md — 白墙 Rust 版接口与数据规格

> 本文档从 Next.js 原版（github.com/123456Zhe/biaobaiqiang，commit `c08b989`）逐文件提炼，
> 是 Rust 重写版（`biaobaiqiang-rs`）的实现依据。Rust 版必须与本文档逐条一致，
> 现有生产 SQLite 数据库文件能被 Rust 版直接打开（硬要求）。

## 0. 总体约定

- 监听 `0.0.0.0:3000`，部署在 Caddy 反代之后，**不做 TLS**。
- 单二进制 + 静态托管页面（Axum + rusqlite + tokio + serde）。
- 环境变量与原版同名同义：

| 变量 | 默认 | 说明 |
|---|---|---|
| `DATABASE_URL` | — | `file:./prisma/dev.db` 格式，只取 `file:` 后路径 |
| `ADMIN_PASSWORD` | — | 管理密码；生产缺失/空/弱默认值拒绝启动 |
| `SESSION_SECRET` | — | 会话 HMAC 密钥；同上 |
| `WECHAT_TOKEN` | `""` | 公众号验签 token，空则 `/api/wechat` 返回 500 |
| `PUBLIC_SITE_URL` | `""` | 公众号回复里的站点链接 |
| `VAPID_PUBLIC_KEY` / `VAPID_PRIVATE_KEY` / `VAPID_SUBJECT` | `""` / `""` / `mailto:admin@example.com` | Web Push；未配置则推送整体禁用 |
| `OPENAI_API_KEY` | `""` | 空 → 文本/图片审核返回 `error` |
| `OPENAI_BASE_URL` | `https://api.openai.com/v1` | 末尾 `/` 去除 |
| `OPENAI_MODEL` | `gpt-4o-mini` | 文本审核模型 |
| `OPENAI_VISION_MODEL` | 同 `OPENAI_MODEL` | 图片审核模型 |
| `OPENAI_REASONING_EFFORT` | `""` | 非空则请求带 `reasoning_effort` |
| `OPENAI_MODERATION_TIMEOUT_MS` | `15000` | 文本审核单次超时 |
| `OPENAI_MODERATION_RETRIES` | `2` | 文本审核重试次数（下限 0） |
| `OPENAI_VISION_TIMEOUT_MS` | `30000` | 图片审核单次超时 |
| `OPENAI_VISION_RETRIES` | `0` | 图片审核重试次数（下限 0） |
| `OPENAI_IMAGE_CONCURRENCY` | `3` | 图片审核并发上限，clamp 到 [1,9] |
| `UPLOAD_DIR` | `./public/uploads` | 上传目录 |
| `PORT` | `3000` | 监听端口（原版由 next start 约定） |

- `NODE_ENV=production`（或 `RUST_ENV=production`）时执行启动强校验：`ADMIN_PASSWORD`、`SESSION_SECRET`
  缺失 / 空白 / 属于公开弱默认值集合 `{admin123, dev-secret-change-me, change-me-in-prod,
  change-me-in-production, please-change-this, change-me}` → 打印错误并**退出进程**。
  非生产环境放行并警告（开发默认密码 `admin123`、默认 secret `dev-only-insecure-secret`）。
- 时间戳：SQLite 列为 Prisma `DateTime`，实际存储为 **毫秒整数**（Prisma 5.x 写入格式）。
  Rust 版读写均用毫秒整数；读取时兼容 `YYYY-MM-DD HH:MM:SS` 字符串（Prisma 旧数据）。
- API 输出的 `createdAt` 一律为 ISO-8601 UTC 字符串，秒零填充（如 `2026-11-28T09:15:21.209Z`）。
- JSON 数值字段不使用浮点；`pinned` / `read` / `ok` 为布尔。

## 1. 数据模型（SQLite 正本）

9 张表，表名/列名/索引与 Prisma 生成的完全一致（见 `migration/schema.sql`）：

- **Post**: id PK AUTOINCREMENT, content TEXT NOT NULL, author TEXT?, target TEXT?, tag TEXT?,
  images TEXT NOT NULL DEFAULT '[]'(JSON 数组字符串), status TEXT DEFAULT 'pending'(pending/approved/rejected),
  source TEXT DEFAULT 'web'(web/wechat/app), openId TEXT?, visitorId TEXT?, wechatNo INT?,
  likeCount INT DEFAULT 0, pinned BOOLEAN DEFAULT false, aiVerdict TEXT?, aiReason TEXT?, createdAt DATETIME。
  索引：(status,createdAt) (status,pinned) (status,tag) (openId,createdAt) (visitorId)。
- **Like**: id PK, postId INT, visitorId TEXT, createdAt；UNIQUE(postId,visitorId)，INDEX(visitorId)。
- **Comment**: id PK, postId INT, name TEXT?, content TEXT, status DEFAULT 'pending', visitorId TEXT?,
  replyToId INT?, replyToName TEXT?, likeCount INT DEFAULT 0, aiVerdict TEXT?, aiReason TEXT?, createdAt。
  索引：(postId,status) (status,createdAt) (visitorId)。
- **CommentLike**: id PK, commentId INT, visitorId TEXT, createdAt；UNIQUE(commentId,visitorId)，INDEX(visitorId)。
- **Notification**: id PK, audience TEXT(visitor/admin), visitorId TEXT?, type TEXT(approved/rejected/pending/pending_comment),
  postId INT?, title TEXT, body TEXT?, read BOOLEAN DEFAULT false, createdAt。
  索引：(audience,visitorId,read) (audience,read,createdAt)。
- **PushSubscription**: id PK, endpoint TEXT UNIQUE, p256dh TEXT, auth TEXT, audience TEXT, visitorId TEXT?, createdAt。
  索引：(audience,visitorId)。
- **SensitiveWord**: word TEXT PRIMARY KEY。
- **AdminLog**: id PK, action TEXT, postId INT?, detail TEXT?, createdAt。
- **Announcement**: id PK, content TEXT, active BOOLEAN DEFAULT true, createdAt。

## 2. 业务规则

### 2.1 审核流程
1. 敏感词 DFA 命中 → 投稿/评论/公告直接 400，错误信息带命中的词（小写化匹配，词库存 DB `SensitiveWord`；
   首次使用时若表为空则从 `words/default.json` 播种；后台改词库即时生效）。
2. AI 文本审核（OpenAI 兼容 `/chat/completions`，system prompt 与原版逐字一致，temperature 0，max_tokens 2048）：
   - `approved` → 直接 `status=approved` 发布；
   - `rejected` → 投稿/评论返回 400 `{error, reason}`，不落库（评论亦不落库）；
   - `uncertain` / `error` → 落库 `status=pending` 等人工复审。
   - 评论特例：AI `error` 时不落库，返回 400 `{"error":"审核服务暂时不可用，请稍后重试"}`。
   - 未配置 `OPENAI_API_KEY` → verdict=error（投稿进 pending；评论拒绝）。
3. AI 图片审核（base64 data URL 进 vision 模型，多图**并行**，并发上限 `OPENAI_IMAGE_CONCURRENCY`，
   单张失败不重试；任一张 `rejected` 后不再启动排队中的图片）：
   - 任一张 rejected → 400 `{error:"图片未通过审核", reason}`，已保存的图片文件全部删除；
   - 结果聚合：文本 verdict 非 approved 优先作为最终 verdict；否则取图片最差 verdict
     （uncertain 优先于 error），原因拼接 `文本：...；图片：...`（截 200 字，全正常写 `正常`）。
4. 后台人工：approve/reject/pin/unpin/delete（单条与批量），写 `AdminLog`，pending 通知批量已读，
   通过/拒绝/删除时给作者（visitorId 存在时）发 `approved`/`rejected` 站内通知。

### 2.2 限流（内存滑动窗口）
- key 维度：`投稿=裸 IP`，`点赞=like:{ip}`，`评论=comment:{ip}`，`评论点赞=comment-like:{ip}`；
  每桶记时间戳数组，**10 分钟窗口最多 3 次**，超出直接 429（不记本次）。
- 登录：`admin-login:{ip}`，**10 分钟最多 5 次**（失败也计次，计次在密码校验前），
  超限 429 + `Retry-After: 600`；成功清零该 key；失败固定延迟 500ms。
- IP 提取：**只信 `X-Real-IP`，否则取 `X-Forwarded-For` 末跳**，都没有则 `unknown`。
  绝不取 XFF 首项（客户端可伪造）。

### 2.3 上传
- 仅 `image/jpeg | image/png | image/webp`，单张 ≤ 5MB，最多 9 张。
- 文件名 `{Date.now}-{12hex随机}.{jpg|png|webp}`，URL 形如 `/api/uploads/{name}`。
- 任一张保存失败：删除已保存文件并返回 400（消息为具体错误）。

### 2.4 管理员会话
- Cookie 名 `admin_session`，值 `{ts毫秒}.{HMAC-SHA256(ts, SESSION_SECRET) 的 hex}`。
- 有效期 12 小时（按 ts 计算）；`httpOnly; SameSite=Lax; Path=/`，`secure` 由
  `x-forwarded-proto` 首段或 referer 前缀是否 https 决定。
- 密码比较：sha256 后 timingSafeEqual。
- 登出（DELETE）把当前 sig 加入内存撤销名单，verify 时拒绝。
- `x-visitor-id` 请求头：合法格式 `^[a-zA-Z0-9-]{8,64}$`，用于点赞/评论归属、通知、mine 等访客身份。

### 2.5 公众号
- GET 验签：`sha1(sort(token, timestamp, nonce) 拼接) == signature` → 原样返回 `echostr`；否则 403。
- POST：验签失败 403；XML 解析失败/空回复 → `success`（text/plain）；被动回复 XML（text 类型）。
- 消息去重：同一 MsgId 10 分钟内只处理一次，重复返回 success。
- 欢迎语/帮助/「我的」/「墙」/「网站」等文案按 `wechat/handlers.ts` 逐字移植；
  微信投稿先落库 pending（wechatNo = max+1），AI 审核异步执行（不阻塞 5 秒回复窗口）。

### 2.6 Web Push
- 订阅 upsert（endpoint 唯一）；未配置 VAPID 时 GET key 返回 null、订阅仍可写库但发送跳过。
- **fail-closed**：给访客推送时若 visitorId 缺失 → 不发送（绝不广播）。
- 发送失败且状态码 404/410 → 删除该订阅。
- 管理员通知推送 URL：`/admin`（approved 且有 postId 时 `/post/{id}`）；访客 `/notifications`。

### 2.7 SSE（`/api/notifications/stream`）
- `text/event-stream`，每 5 秒对比一次快照 key（unread + items 的 id+read 位图），
  变化 → `event: snapshot`；不变 → `event: ping`（data `{}`）；另有 15 秒 keep-alive ping。
- 初始连接立即发一次 tick。断开由请求取消驱动。

## 3. 接口目录

约定：以下 JSON 字段按原版输出顺序列出；`错误` 一律 `{"error": "..."}`（部分带 `reason`）。
鉴权列：无 / visitor(`x-visitor-id` 合法头或参数) / admin(`admin_session` Cookie)。

### 公开接口

| # | 方法+路径 | 鉴权 | 请求 | 成功响应 | 错误 |
|---|---|---|---|---|---|
| 1 | GET `/api/posts?cursor&take&q&tag` | 无（visitor 可选） | query：`take` 默认 20、上限 50、非数字或 <1 → 400；`cursor` 须 `^\d+$` 否则 400；`q` 搜索词；`tag` 须属于 [表白,寻物,吐槽,交友,其他] 否则忽略 | `{items:[PublicPost], pinned:[PublicPost], announcements:[{id,content,active,createdAt}], nextCursor:int|null}`；搜索时 pinned 为 `[]`；公告取 active 最新 5 条；pinned 无分页全量返回 | 400 无效 take/cursor |
| 2 | POST `/api/posts`（multipart） | 无（IP 限流 3/10min） | form 字段：content(必填≤1000), author?, target?, visitorId?, tag?, images[]（≤9 张） | `{ok:true, id, status}` | 429 频繁 / 400 内容为空 / 400 超 1000 字 / 400 超图数 / 400 敏感词 `内容包含敏感词：{word}` / 400 AI 拒 `{error:"内容未通过审核", reason}` / 400 图片错（类型/大小/数量，附带清理）/ 400 图片拒 `{error:"图片未通过审核", reason}` |
| 3 | GET `/api/posts/{id}` | visitor 可选 | — | `{post:PublicPost, comments:[{id,name,content,createdAt,mine,replyToId,replyToName,likeCount,liked}]}`（评论 asc；post 须 approved；liked=当前访客是否点过赞） | 400 无效 id / 404 `帖子不存在或未通过审核` |
| 4 | POST `/api/posts/{id}/like` | visitor 头必填 | — | `{likeCount}`（自增后） | 429 / 400 无效 id / 400 `无效访客标识` / 404 / 409 `已经点过赞啦`（唯一约束冲突） |
| 5 | POST `/api/posts/{id}/comments` | 无（IP 限流） | JSON `{name?≤20, content(必填≤500), visitorId?, replyToId?}`；replyToId 须指向同帖 approved 评论 | `{ok:true, id, status}` | 429 / 400 无效 id / 404 帖子不存在 / 400 空 / 400 超 500 字 / 400 敏感词 / 400 AI 拒 / 400 AI error（评论特例）/ 400 `回复的评论不存在` |
| 6 | GET `/api/posts/mine?visitorId` | visitor 参数必填 | — | `{items:[{id,content,status,createdAt}](≤50), comments:[{id,postId,content,status,createdAt}](≤50)}`，均按 createdAt desc | 400 `无效访客标识` |
| 7 | DELETE `/api/comments/{id}` | admin 或发评访客 | — | `{ok:true}` | 400 / 404 `评论不存在` / 403 `只能删除自己的评论` |
| 8 | POST `/api/comments/{id}/like` | visitor 头必填 | — | `{likeCount}` | 429 / 400 / 400 `无效访客标识` / 404 `评论不存在`（须 approved）/ 409 已点过 |
| 9 | GET `/api/notifications?visitorId&cursor` | admin 或 visitor | — | `{items:[NotificationDTO](≤20), nextCursor:int|null, unread:int}`（createdAt desc） | 401 `未登录` |
| 10 | POST `/api/notifications` | admin 或 visitor | JSON `{id?, all?}` | `{ok:true}` | 401 |
| 11 | GET `/api/notifications/stream?visitorId` | admin 或 visitor | SSE | 事件 `snapshot` `{unread, items}` / `ping` `{}` | 401 `unauthorized`（text） |
| 12 | GET `/api/push/subscribe` | 无 | — | `{key: string|null}`（VAPID 公钥） | — |
| 13 | POST `/api/push/subscribe` | admin 或 visitor | JSON `{subscription:{endpoint,keys:{p256dh,auth}}, visitorId?}` | `{ok:true}`（endpoint upsert） | 400 `无效订阅` / 401 `缺少身份` |
| 14 | DELETE `/api/push/subscribe` | admin / 订阅归属访客 | JSON `{endpoint, visitorId?}`（兼容头） | `{ok:true}`（幂等：不存在也 ok，不泄露存在性） | 400 `缺少 endpoint` / 403 `只能删除自己的订阅` |
| 15 | GET `/api/uploads/{name}` | 无 | — | 图片字节 + `cache-control: public, max-age=31536000, immutable` | 400（非 `^[a-zA-Z0-9._-]+$`） / 404（扩展名不在白名单或文件不存在） |
| 16 | GET `/api/wechat`（signature,timestamp,nonce,echostr） | 微信验签 | — | 200 echostr（text/plain） | 500 未配 token / 403 验签失败 |
| 17 | POST `/api/wechat` | 微信验签 | XML | XML 被动回复 / `success` | 500 / 403 |

**PublicPost 白名单**（`post-dto.ts`）：`{id, content, author, target, tag, images(原始 JSON 字符串),
likeCount, pinned, createdAt, imageList(解析后数组), liked}`。
绝不含 `openId / visitorId / wechatNo / source / aiVerdict / aiReason / status`。

**NotificationDTO**：`{id, type, postId, title, body, read, createdAt}`。

### 管理接口（均要求 admin 会话，否则 401 `{"error":"未登录"}`）

| # | 方法+路径 | 请求 | 成功响应 | 备注 |
|---|---|---|---|---|
| 18 | POST `/api/admin/auth` | `{password}` | `{ok:true}` + Set-Cookie | 限流 5/10min；格式错误(非 JSON) 400 不计次；密码错 401 `密码错误`（延迟 500ms）；429 + Retry-After:600 |
| 19 | DELETE `/api/admin/auth` | — | `{ok:true}` | 登出 + 撤销 token |
| 20 | GET `/api/admin/auth` | — | `{admin: bool}` | |
| 21 | GET `/api/admin/posts?status&q` | — | `{items:[Post全字段含内部字段]}` take 100, createdAt desc | status 默认 pending；q≤100 搜 content/author/target |
| 22 | POST `/api/admin/posts` | `{ids:[1..100], action:approve|reject|delete}` | `{ok:true, count}` | 去重+过滤非法数字；delete 给访客发 rejected 通知；pending 通知置已读；写 AdminLog |
| 23 | POST `/api/admin/posts/{id}` | `{action: approve|reject|pin|unpin|delete}` | `{ok:true}` | 未知操作 400 `未知操作` |
| 24 | GET `/api/admin/comments?status&q` | — | `{items:[Comment全字段]}` take 100 | q 搜 content/name |
| 25 | POST `/api/admin/comments` | `{ids, action:approve|reject|delete}` | `{ok:true, count}` | delete 计实际删除数；日志 `batch_delete_comment` / `batch_{action}_comment` |
| 26 | POST `/api/admin/comments/{id}` | `{action:approve|reject|delete}` | `{ok:true}` | |
| 27 | GET `/api/admin/words` | — | `{items:[word...]}` word asc | |
| 28 | POST `/api/admin/words` | `{word}` | `{ok:true}` | trim+小写；空 400；upsert；重载 DFA |
| 29 | DELETE `/api/admin/words?word=` | — | `{ok:true}` | 缺参 400 `word 必填`；删除不存在词 → 500（Prisma P2025 行为，Rust 版按 404 容错并记录差异） |
| 30 | GET `/api/admin/stats` | — | `{totals:{posts,pending,approved,rejected,comments,pendingComments,likes,today,week}, daily:[14天{date,count}], sources:[{name,count}], tags:[{name,count}], logs:[最近10条]}` | daily 按本地日（服务器时区）聚合，补零 14 天 |
| 31 | GET `/api/admin/announcements` | — | `{items}` take 100 desc | |
| 32 | POST `/api/admin/announcements` | `{content≤200}` | `{ok:true, item}` | 敏感词检查；日志 detail 取前 50 字 |
| 33 | POST `/api/admin/announcements/{id}` | `{action:toggle|delete}` | `{ok:true}` | toggle 不存在 404 `公告不存在` |

### 页面（Axum 静态托管）

`/`（瀑布流）、`/submit`、`/post/{id}`、`/mine`、`/notifications`、`/admin`、`/admin/login` —
静态 HTML/CSS/JS 复刻原版暖朱砂+宣纸白视觉，复用同一套 `/api/*`。

## 4. 安全红线

1. 生产环境 `ADMIN_PASSWORD` / `SESSION_SECRET` 缺失、空、或属公开弱默认值集合 → 启动即退出（fail-closed）。
2. 公开接口只返回 post-dto 白名单字段，绝不泄漏 `openId` / `visitorId` / `wechatNo` / `source` / `aiVerdict` / `aiReason` / 内部 status。
3. 访客 Web Push 缺 visitorId → 不发送（fail-closed，不广播）。
4. 公众号验签 `sha1(sort(token,timestamp,nonce))`；token 未配置返回 500。
5. 上传路径穿越防护：只允许 `^[a-zA-Z0-9._-]+$` 纯文件名。
6. 限流 IP 只取可信代理头（X-Real-IP / XFF 末跳）。
7. 评论删除 / 推送订阅删除须校验归属；推送订阅删除对不存在 endpoint 返回 ok（幂等，不泄露）。
8. 管理登录失败延迟 500ms + 严格限流，sha256 后 constant-time 比较。
9. cookie `httpOnly` + `SameSite=Lax`；logout 撤销名单防重放。
10. `docker-compose.yml` 不内置任何公开默认密钥（空值交给启动校验拦截）。

## 5. 已知与原版的行为差异声明（详见 GAPS.md）

- Prisma `LIKE contains` 默认对 ASCII 大小写不敏感（SQLite LIKE 语义），Rust 版搜索按同样语义实现（ASCII case-insensitive LIKE）。
- 原版 `DELETE /api/admin/words` 删除不存在的词返回 500；Rust 版语义保持"删除后重载"，对不存在词返回 404（见 GAPS）。
- AI 审核的模型输出天然非确定；接口契约（超时/重试/并发/降级）严格对齐，内容判定不对齐。
