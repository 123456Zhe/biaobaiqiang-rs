# PROGRESS.md — 对照 SPEC.md 的实现进度

图例：✅ 完成 · 🚧 进行中 · ⬜ 未开始

## 阶段 0：工程骨架
- ✅ SPEC.md 接口目录 / 数据模型 / 业务规则 / 安全红线
- ✅ migration/schema.sql（Prisma 5.22 实测 DDL 正本，IF NOT EXISTS 幂等）
- ✅ migration/dev.db（原版 Prisma 创建的参考库副本，仅副本验证用）
- ✅ words/default.json（从原仓库复制）
- ✅ Cargo.toml + main.rs 骨架（Axum + rusqlite + tokio + serde）
- ✅ 启动流程：DATABASE_URL 解析、弱密钥 fail-closed 校验、建表、词库播种

## 阶段 1：核心库
- ✅ db.rs：rusqlite 连接池（r2d2_sqlite），毫秒时间戳读写，ISO 输出
- ✅ dfa.rs：Trie 敏感词匹配 + DB 词库加载 + 热重载
- ✅ ratelimit.rs：滑动窗口（10min/3 默认，登录 5/10min）+ reset + 过期桶清理
- ✅ auth.rs：token 生成/校验/撤销、cookie 设置、timing-safe 密码比较
- ✅ post-dto.rs：公开字段白名单
- ✅ ai.rs：文本/图片审核，并发图片审核（Semaphore 上限、rejected 短路、单图不重试）
- ✅ push.rs：Web Push（JWT ES256 + ECDH + AES-128-GCM，204/404/410 处理）
- ✅ wechat.rs：验签、XML 解析/生成、消息去重、handlers 移植、异步 AI 审核

## 阶段 2：公开 API（SPEC §3 #1-17）
- ✅ GET/POST `/api/posts`（列表瀑布流 + 分页 + 搜索 + 置顶 + 公告；multipart 投稿全流程）
- ✅ GET `/api/posts/{id}`（详情 + 评论 + liked/mine）
- ✅ POST `/api/posts/{id}/like`（去重 409 / 429）
- ✅ POST `/api/posts/{id}/comments`（审核全流程）
- ✅ GET `/api/posts/mine`
- ✅ DELETE `/api/comments/{id}`（admin 或本人）
- ✅ POST `/api/comments/{id}/like`
- ✅ GET/POST `/api/notifications`
- ✅ GET `/api/notifications/stream`（SSE：snapshot/ping/keepalive）
- ✅ GET/POST/DELETE `/api/push/subscribe`
- ✅ GET `/api/uploads/{name}`（白名单 + 防穿越 + immutable 缓存）
- ✅ GET/POST `/api/wechat`（验签 + 被动回复）

## 阶段 3：管理 API（SPEC §3 #18-33）
- ✅ POST/DELETE/GET `/api/admin/auth`（限流 5/10min、失败延迟、撤销名单）
- ✅ GET/POST `/api/admin/posts`、POST `/api/admin/posts/{id}`
- ✅ GET/POST `/api/admin/comments`、POST `/api/admin/comments/{id}`
- ✅ GET/POST/DELETE `/api/admin/words`（改词即时生效）
- ✅ GET `/api/admin/stats`（totals/daily14/sources/tags/logs）
- ✅ GET/POST `/api/admin/announcements`、POST `/api/admin/announcements/{id}`

## 阶段 4：前端页面（静态托管）
- ✅ 首页瀑布流 /（分页、搜索、标签、置顶、公告、点赞、图片格、SSE 通知铃）
- ✅ /submit 投稿页（标签、图预览、visitorId、结果反馈）
- ✅ /post/{id} 详情页（评论、回复、评论点赞、删自己的评论）
- ✅ /mine 我的投稿（posts + comments 两栏）
- ✅ /notifications 通知页（列表、已读、全部已读）
- ✅ /admin/login + /admin 管理后台（登录、待审 tab、全部 tab、搜索、批量/单条操作、词库、公告、统计看板、通知）
- ✅ sw.js（Web Push service worker）
- ✅ 视觉：暖朱砂 + 宣纸白、宋体标题、黑体正文、无紫蓝渐变

## 阶段 5：测试
- ✅ 限流触发测试（rate_limit_exceeded）
- ✅ 敏感词拒绝测试（sensitive_word_rejected / dfa 分词）
- ✅ DTO 字段不泄漏内部 ID 测试（dto_does_not_leak_internal_fields）
- ✅ 启动弱密钥被拒测试（startup_weak_secret_rejected）
- ✅ 点赞去重测试（like_deduped）
- ✅ 数据兼容测试（prisma_db_readable + 毫秒时间戳兼容）
- ✅ 全部 cargo test 通过（14 passed）

## 阶段 6：验证与交付（全部完成）
- ✅ cargo build --release 成功
- ✅ cargo test 15/15 通过（限流/敏感词/DTO 泄漏/弱密钥/点赞去重/库兼容/LIKE 回归）
- ✅ VERIFY.md：真实 Prisma 库全流程验证 + 原版 vs Rust 同库对照 29/29 一致 + 写路径语义一致
- ✅ 验证中发现并修复 3 个 bug（LIKE 尾部 %、微信 CDATA、CORS preflight）
- ✅ GAPS.md（含 Web Push 实现说明与真机验收建议）
- ✅ Dockerfile（多阶段，二进制 ~5MB）+ docker-compose.yml（卷映射与原版一致）+ .env.example + .dockerignore
- ✅ README.md（编译/启动/从原版迁移数据步骤）
- ✅ 原仓库零改动（npm install/build 后 package-lock.json 已 git checkout 还原，最终 `git status` 0 改动）
