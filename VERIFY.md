# VERIFY.md — 数据库兼容验证与接口对照结果

> 验证时间：2026-11-28 · 环境：Linux x64 · Rust 1.97 / Node 22 / Prisma 5.22 / Next 16.4.5
> 原版参考：github.com/123456Zhe/biaobaiqiang @ `c08b989`（只读 clone，零改动）

## 1. 数据库兼容验证（硬要求）

**方法**：`migration/dev.db` 是用原版 Prisma 5.22 + `prisma db push` 真实生成的库副本（未手工改结构）。
Rust 版直接打开该副本跑全流程（绝不触碰生产库）。

| 验证项 | 结果 |
|---|---|
| Prisma 生成的库文件被 Rust 版直接打开 | ✅（单测 `db::compat_tests::prisma_db_readable`） |
| `schema.sql` 幂等应用到 Prisma 库（无操作）/ 新库（建全结构） | ✅ |
| 表名/列名/索引与 Prisma 生成 DDL 逐列一致（9 张表 + 17 个索引） | ✅ |
| `createdAt` 时间戳语义：Prisma 5.x 存**毫秒整数**，Rust 读写毫秒，兼容读取旧字符串日期 | ✅（实测见下） |
| 在 Prisma 库上跑全流程 | ✅ 见下表 |

**时间戳实测**（决定 Rust 存储格式的依据）：
- Prisma `create` 写入 `1795857387538`（integer，毫秒）→ Rust 读出 `2026-11-28T09:16:27.538Z` ✓
- Rust 写毫秒整数 → Prisma 读回正常 Date ✓
- SQLite `CURRENT_TIMESTAMP` 默认值（字符串 `2026-11-28 09:16:41`，仅当绕过 ORM 插入时出现）→ Rust `parse_ts_text` 兼容读取 ✓

**全流程验证**（在 Prisma 创建的真实库上，通过 HTTP 实测）：

| 流程 | 结果 |
|---|---|
| 列表读取 Prisma 写入的种子帖 | ✅ |
| 投稿（无 AI → pending + aiVerdict=error + AdminLog/Notification 落库） | ✅ |
| 敏感词命中 400 带词；词库增删即时生效 | ✅ |
| AI mock：approved 直接上墙 / rejected 400 / uncertain 转 pending | ✅ |
| 管理员 approve/reject/pin/unpin/delete（含访客通知、pending 通知已读、AdminLog） | ✅ |
| 评论：approved / rejected / uncertain→pending / AI error 特例 400 不落库 | ✅ |
| 点赞去重（409 + 计数一次）；评论点赞 | ✅ |
| 图片上传（1×1 PNG）：保存、审核、`/api/uploads/` 直出 200 image/png | ✅ |
| 类型白名单拒绝（gif→400 仅支持 jpg/png/webp）、9 图上限 400 | ✅ |
| 路径穿越 400、未知扩展 404 | ✅ |
| 通知列表/已读/全部已读/未读数/SSE snapshot 事件 | ✅ |
| 推送订阅 upsert / 无效 400 / 缺身份 401 / 归属删除 403 / 幂等删除 | ✅ |
| 公告创建→首页展示 / toggle→隐藏 / delete | ✅ |
| 管理登录：Set-Cookie、限流 5 次后 429+`Retry-After: 600`、成功清零、登出撤销 | ✅ |
| 公众号：验签 GET 回 echostr / 错签 403 / token 未配 500 | ✅ |
| 公众号消息：投稿（wechatNo 递增、异步 AI 审核后 approved）/「我的」/「墙」/「网址」/帮助/敏感词拒绝/MsgId 去重 | ✅ |
| 限流：同 IP 第 4 次投稿 429（X-Real-IP 维度隔离） | ✅ |
| CORS：`/api/posts*` 响应带头、OPTIONS 204 | ✅ |
| 页面：`/` `/submit` `/post/{id}` `/mine` `/notifications` `/admin` `/admin/login` 全 200，DOM 断言 8/8 | ✅ |

## 2. 接口对照测试（原版 Next.js vs Rust 版逐接口 diff）

**方法**：原版以生产模式启动（`next build` + 独立服务，端口 3100），Rust 版监听 3000，
**两边打开同一份 SQLite 库副本**，`compare.mjs` 对同一组请求分别打两版，
规范化（时间戳→`<time>`、键排序）后逐字段 diff 响应 JSON + 状态码。

```
29/29 一致 ✅
✅ posts 列表 / 搜索 / 非法 take(400) / 非法 cursor(400)
✅ posts 详情 / 404 / 非法 id(400)
✅ mine 缺参(400) / 正常
✅ notifications 未登录(401) / 访客
✅ push key / 无效订阅(400) / 缺身份(401)
✅ uploads 404
✅ admin 全部接口未登录(401)
✅ admin 登录(200) / posts / comments / words / stats / announcements / notifications（admin 会话）
✅ admin 错误密码 401
```

**写路径对照**（两版各自写同一初始库的克隆，对比响应结构与落库语义）：

| 操作 | 原版 | Rust | 一致性 |
|---|---|---|---|
| multipart 投稿（无 AI key） | `{ok:true,id,status:"pending"}` | 同结构同语义 | ✅ |
| 点赞（同 visitor 二次） | 首次 200 `{likeCount:1}`，二次 409 | 同 | ✅ |
| 评论（无 AI key） | 400 `审核服务暂时不可用，请稍后重试` | 同 | ✅ |

## 3. 测试清单（`cargo test`，15 通过）

- `rate_limit_exceeded`：10min/3 触发 + 被拒不计次 + reset 清零
- `client_ip_prefers_real_ip_and_last_xff_hop`：X-Real-IP 优先 / XFF 末跳 / unknown
- `sensitive_word_rejected_via_api_layer`：默认词库命中、后台增删词即时生效
- `dto_does_not_leak_internal_fields`：白名单字段在、`openId/visitorId/wechatNo/source/aiVerdict/aiReason/status` 绝不出现
- `startup_weak_secret_rejected`（config + auth 两处）：生产缺省/空/6 个公开弱默认值拒绝启动，强随机通过，开发环境放行
- `like_deduped`：UNIQUE(postId,visitorId) 拦截 + 计数只加一次
- `prisma_db_readable`：真实 Prisma 库直接打开 + 毫秒时间戳断言
- `dfa_matches_and_cases`：Trie 命中 / 大小写归一 / 未命中
- `password_check_and_visitor_validation`、`safe_json_array_tolerates_garbage`、`like_*` SQL 回归

## 4. 修复记录（验证中发现）

1. **搜索 LIKE 缺尾部 `%`**：原版 Prisma `contains` 语义为 `%q%`，修复后加 `like_on_real_verify_db` 回归测试。
2. **微信 XML CDATA 未剥离**：导致消息内容带 `<![CDATA[..]]>` 前缀，全部指令失效；修复后全指令通过。
3. **CORS preflight 405**：补 `/api/posts*`、`/api/uploads/*` 的 OPTIONS 路由，现返回 204 + 完整 CORS 头。

## 5. 结论

- 数据库兼容（硬要求）：**通过**——生产 SQLite 文件可被 Rust 版直接打开并跑通全流程。
- 接口行为：**29/29 只读对照一致 + 写路径语义一致**。
- 覆盖 SPEC.md 全部 33 个接口 + 页面 + 公众号入口。
