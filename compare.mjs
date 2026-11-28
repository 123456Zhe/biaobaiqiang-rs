// 原版对照 diff 脚本：同一组请求分别打原版(Next.js)与 Rust 版，逐接口对比响应 JSON。
// 用法：node compare.mjs <原版base> <rust版base> <管理员密码>
import { execSync } from "node:child_process";

const ORIG = process.argv[2] || "http://localhost:3100";
const RS = process.argv[3] || "http://localhost:3000";
const PASSWORD = process.argv[4] || "admin123";

const results = [];
let cookieOrig = "";
let cookieRs = "";

function normalize(x) {
  if (x === null || x === undefined) return x;
  if (Array.isArray(x)) return x.map(normalize);
  if (typeof x === "object") {
    const o = {};
    for (const k of Object.keys(x).sort()) {
      // 时间字段每次都不同，标记为 <time>
      if (["createdAt", "createTime"].includes(k)) o[k] = "<time>";
      else o[k] = normalize(x[k]);
    }
    return o;
  }
  if (typeof x === "string" && /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}/.test(x)) return "<time>";
  return x;
}

async function call(base, path, opts = {}, cookie = "") {
  const headers = { ...(opts.headers || {}) };
  if (cookie) headers.cookie = cookie;
  const res = await fetch(base + path, { ...opts, headers });
  const setCookie = res.headers.get("set-cookie") || "";
  let body = null;
  const text = await res.text();
  try { body = JSON.parse(text); } catch { body = text; }
  return { status: res.status, body, setCookie };
}

async function compare(name, path, opts = {}, useCookie = false) {
  const ro = await call(ORIG, path, opts, useCookie ? cookieOrig : "");
  const rr = await call(RS, path, opts, useCookie ? cookieRs : "");
  if (useCookie) {
    cookieOrig = ro.setCookie.split(";")[0] || cookieOrig;
    cookieRs = rr.setCookie.split(";")[0] || cookieRs;
  }
  const no = normalize(ro.body);
  const nr = normalize(rr.body);
  const same = ro.status === rr.status && JSON.stringify(no) === JSON.stringify(nr);
  results.push({ name, path, same, origStatus: ro.status, rsStatus: rr.status });
  if (!same) {
    console.log(`\n=== DIFF [${name}] ${path}`);
    console.log("orig:", ro.status, JSON.stringify(no).slice(0, 400));
    console.log("rust:", rr.status, JSON.stringify(nr).slice(0, 400));
  }
  return { ro, rr };
}

// ===== 公开接口 =====
await compare("posts 列表", "/api/posts?take=5");
await compare("posts 搜索", "/api/posts?take=5&q=" + encodeURIComponent("天气"));
await compare("posts 非法 take", "/api/posts?take=abc");
await compare("posts 非法 cursor", "/api/posts?cursor=xyz");
await compare("posts 详情", "/api/posts/1");
await compare("posts 详情 404", "/api/posts/99999");
await compare("posts 详情 非法id", "/api/posts/abc");
await compare("mine 缺参", "/api/posts/mine");
await compare("mine 正常", "/api/posts/mine?visitorId=compare-visitor");
await compare("notifications 未登录", "/api/notifications");
await compare("notifications 访客", "/api/notifications?visitorId=compare-visitor");
await compare("push key", "/api/push/subscribe");
await compare("push 无效订阅", "/api/push/subscribe", { method: "POST", headers: { "content-type": "application/json" }, body: "{}" });
await compare("push 缺身份", "/api/push/subscribe", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ subscription: { endpoint: "https://x", keys: { p256dh: "a", auth: "b" } } }) });
await compare("uploads 404", "/api/uploads/none-exist.jpg");
await compare("admin posts 未登录", "/api/admin/posts");
await compare("admin comments 未登录", "/api/admin/comments");
await compare("admin words 未登录", "/api/admin/words");
await compare("admin stats 未登录", "/api/admin/stats");
await compare("admin announcements 未登录", "/api/admin/announcements");
await compare("admin auth GET", "/api/admin/auth");

// ===== 管理员登录后 =====
await compare("admin 登录", "/api/admin/auth", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ password: PASSWORD }) }, true);
await compare("admin posts pending", "/api/admin/posts?status=pending", {}, true);
await compare("admin comments pending", "/api/admin/comments?status=pending", {}, true);
await compare("admin words", "/api/admin/words", {}, true);
await compare("admin stats", "/api/admin/stats", {}, true);
await compare("admin announcements", "/api/admin/announcements", {}, true);
await compare("admin notifications", "/api/notifications", {}, true);

// ===== 登录限流语义（只对比状态码，避免污染后续）=====
const rlo = await call(ORIG, "/api/admin/auth", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ password: "wrong" }) });
const rlr = await call(RS, "/api/admin/auth", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ password: "wrong" }) });
results.push({ name: "admin 错误密码 401", path: "/api/admin/auth", same: rlo.status === rlr.status, origStatus: rlo.status, rsStatus: rlr.status });

// ===== 汇总 =====
const failed = results.filter((r) => !r.same);
console.log("\n========== 对照结果 ==========");
for (const r of results) {
  console.log(`${r.same ? "✅" : "❌"} ${r.name} (orig:${r.origStatus} rust:${r.rsStatus})`);
}
console.log(`\n${results.length - failed.length}/${results.length} 一致`);
if (failed.length) process.exit(1);
