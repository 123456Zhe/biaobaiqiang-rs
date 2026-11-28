# 白墙 Rust 版（biaobaiqiang-rs）

用 **Rust（Axum + rusqlite + tokio + serde）** 重写的校园表白墙「白墙」后端与页面，
按原版 Next.js 项目（github.com/123456Zhe/biaobaiqiang）的功能与接口 1:1 移植。

- 单个二进制、低内存（2G 部署机充裕）、监听 3000、置于 Caddy 反代之后（不做 TLS）
- **直接打开现有生产 SQLite 数据库**（表/列/索引与 Prisma 5.22 生成的完全一致，硬要求已验证，见 VERIFY.md）
- 环境变量与原版同名同义；启动弱密钥校验行为一致

## 目录结构

```
biaobaiqiang-rs/
├── src/                  # Rust 源码（main/config/db/dfa/ratelimit/auth/post_dto/ai/push/wechat/notifications/routes）
├── public/               # 静态页面（首页/投稿/详情/我的/通知/管理后台/登录/sw.js）
├── migration/
│   ├── schema.sql        # 数据库正本（幂等建表；与 Prisma db push 产物逐列一致）
│   └── dev.db            # 原版 Prisma 创建的参考库副本（验证用，生产请用自己的库）
├── words/default.json    # 初始敏感词库（表空时自动播种）
├── SPEC.md               # 接口目录 / 数据模型 / 业务规则 / 安全红线
├── PROGRESS.md           # 对照 SPEC 的实现进度
├── VERIFY.md             # 数据库兼容验证 + 29/29 接口对照结果
├── GAPS.md               # 与原版的已知差异清单
├── compare.mjs           # 原版 vs Rust 版逐接口 diff 脚本
├── Dockerfile / docker-compose.yml
└── README.md
```

## 编译

```bash
cargo build --release
# 产物：target/release/biaobaiqiang-rs
```

依赖：Rust 1.75+（无需系统 SQLite，rusqlite bundled）。

## 启动

```bash
export DATABASE_URL="file:./prisma/dev.db"     # 现有生产库直接指过来
export ADMIN_PASSWORD="<强随机值>"              # 生产必填；缺失/空/弱默认值拒绝启动
export SESSION_SECRET="<强随机值>"              # 同上
# 可选：WECHAT_TOKEN / PUBLIC_SITE_URL / VAPID_* / OPENAI_*
./target/release/biaobaiqiang-rs               # 监听 0.0.0.0:3000
```

- 开发环境（`NODE_ENV != production`）允许用默认密码 `admin123` 调试，启动时会打警告。
- 生产环境 `ADMIN_PASSWORD` / `SESSION_SECRET` 缺失、为空、或属于公开弱默认值集合时**启动即退出**（fail-closed）。
- 弱默认值集合：`admin123, dev-secret-change-me, change-me-in-prod, change-me-in-production, please-change-this, change-me`。

## 从原版迁移数据

1. **停原版容器/进程**（避免写冲突）。
2. 备份：`sqlite3 prisma/dev.db ".backup prisma/dev.db.bak"`。
3. Rust 版 `DATABASE_URL` 直接指向该库文件（如 `file:/app/data/dev.db`），启动即可——
   结构完全兼容，无需迁移脚本。uploads 卷原样复用（`UPLOAD_DIR` 指向原 uploads 目录）。
4. 首次启动会自动补齐缺失索引（幂等，`IF NOT EXISTS`），不动数据。

## Docker 部署

```bash
cp .env.example .env    # 设置 ADMIN_PASSWORD / SESSION_SECRET / WECHAT_TOKEN / PUBLIC_SITE_URL
docker compose up -d --build
```

卷映射与原版一致：`biaobaiqiang_data → /app/data`（SQLite）、`biaobaiqiang_uploads → /app/public/uploads`（图片）。
Caddy 反代示例（与原版相同，注入 `X-Real-IP`）：

```
qiang.zhezhe.online {
    reverse_proxy 127.0.0.1:3000 {
        header_up X-Real-IP {remote_host}
    }
}
```

## 接口

完整目录见 **SPEC.md**（33 个接口逐个列出）。摘要：

- 公开：`GET/POST /api/posts`、`GET /api/posts/{id}`、`POST /api/posts/{id}/like|comments`、
  `GET /api/posts/mine`、`DELETE /api/comments/{id}`、`POST /api/comments/{id}/like`、
  `GET/POST /api/notifications`、`GET /api/notifications/stream`(SSE)、
  `GET/POST/DELETE /api/push/subscribe`、`GET /api/uploads/{name}`、`GET/POST /api/wechat`
- 管理：`POST/DELETE/GET /api/admin/auth`、`/api/admin/posts[/{id}]`、`/api/admin/comments[/{id}]`、
  `/api/admin/words`、`/api/admin/stats`、`/api/admin/announcements[/{id}]`
- 页面：`/` `/submit` `/post/{id}` `/mine` `/notifications` `/admin` `/admin/login`

## 安全约定（与原版一致）

- 生产弱密钥拒绝启动；密码 sha256 后 constant-time 比较；登出 token 撤销名单
- 公开接口只返回白名单字段，绝不泄漏 `openId/visitorId/wechatNo/source/aiVerdict/aiReason`
- 限流 IP 只取 `X-Real-IP` 或 `XFF` 末跳（可信代理注入）；投稿/点赞/评论 10 分钟 3 次，管理登录 10 分钟 5 次（失败也计次 + 500ms 延迟 + 429 `Retry-After: 600`）
- 上传类型白名单（jpg/png/webp）+ 5MB + 9 张上限 + 文件名防穿越
- 访客 Web Push 缺 visitorId 不发送（fail-closed）；订阅删除校验归属
- 公众号验签 `sha1(sort(token,timestamp,nonce))`；token 未配置返回 500
- 敏感词 DFA：命中即拒；词库存 DB，后台增删即时生效；首次空表从 `words/default.json` 播种
- AI 审核：approved 直接发布；uncertain/error 进 pending（评论 error 直接拒绝不落库）；
  rejected 打回。图片多张**并行**审核（并发上限 3，可配），单张失败不重试，任一 rejected 短路

## 测试与验证

```bash
cargo test          # 15 个测试（限流/敏感词/DTO 泄漏/弱密钥/点赞去重/库兼容…）
node compare.mjs http://<原版>:3100 http://<Rust版>:3000 <管理员密码>   # 逐接口 diff，29/29 一致
```

详见 VERIFY.md（兼容验证）与 GAPS.md（差异清单）。
