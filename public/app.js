// 白墙 Rust 版公共 JS：访客身份、时间格式化、顶栏通知铃、SSE
function getVisitorId() {
  let id = localStorage.getItem("visitor_id");
  if (!id || !/^[a-zA-Z0-9-]{8,64}$/.test(id)) {
    id = crypto.randomUUID();
    localStorage.setItem("visitor_id", id);
  }
  return id;
}

function timeAgo(s) {
  const diff = Date.now() - new Date(s).getTime();
  const m = Math.floor(diff / 60000);
  if (m < 1) return "刚刚";
  if (m < 60) return `${m} 分钟前`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h} 小时前`;
  const day = Math.floor(h / 24);
  if (day < 30) return `${day} 天前`;
  return new Date(s).toLocaleDateString("zh-CN");
}

function parseImages(raw) {
  try {
    const v = JSON.parse(raw);
    return Array.isArray(v) ? v.filter((x) => typeof x === "string") : [];
  } catch {
    return [];
  }
}

const TYPE_META = {
  approved: { icon: "✓", color: "var(--color-moss)" },
  rejected: { icon: "✕", color: "var(--color-amber)" },
  pending: { icon: "✎", color: "var(--color-vermilion)" },
  pending_comment: { icon: "💬", color: "var(--color-vermilion)" },
};

// ===== 顶栏通知铃 =====
function setupBell() {
  const wrap = document.getElementById("bell-wrap");
  if (!wrap) return;
  let items = [];
  let unread = 0;
  let authed = false;

  wrap.innerHTML = `
    <button class="bell-btn" id="bell-btn" title="通知">🔔<span class="bell-badge" id="bell-badge" style="display:none">0</span></button>
    <div class="bell-panel" id="bell-panel" style="display:none">
      <div class="panel-head"><span>通知</span><button id="bell-readall">全部已读</button></div>
      <div id="bell-list"></div>
    </div>`;
  const btn = document.getElementById("bell-btn");
  const panel = document.getElementById("bell-panel");
  const badge = document.getElementById("bell-badge");
  const list = document.getElementById("bell-list");

  btn.addEventListener("click", () => {
    panel.style.display = panel.style.display === "none" ? "block" : "none";
  });
  document.addEventListener("click", (e) => {
    if (!wrap.contains(e.target)) panel.style.display = "none";
  });
  document.getElementById("bell-readall").addEventListener("click", async () => {
    await fetch("/api/notifications", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ all: true }),
    });
  });

  function render() {
    badge.style.display = unread > 0 ? "flex" : "none";
    badge.textContent = unread > 99 ? "99+" : String(unread);
    if (items.length === 0) {
      list.innerHTML = '<div class="bell-empty">还没有通知</div>';
      return;
    }
    list.innerHTML = items
      .map((n) => {
        const meta = TYPE_META[n.type] || { icon: "•", color: "var(--color-ink-muted)" };
        return `<div class="notif-item ${n.read ? "" : "unread"}">
          <span class="notif-icon" style="color:${meta.color}">${meta.icon}</span>
          <div class="notif-body">
            <div class="notif-title">${esc(n.title)}</div>
            ${n.body ? `<div class="notif-text">${esc(n.body)}</div>` : ""}
          </div>
          <span class="notif-time">${timeAgo(n.createdAt)}</span>
        </div>`;
      })
      .join("");
  }

  function applySnapshot(data) {
    items = data.items || [];
    unread = data.unread || 0;
    render();
  }

  fetch("/api/admin/auth")
    .then((r) => r.json())
    .then((d) => {
      authed = !!d.admin;
      const qs = authed ? "" : `?visitorId=${encodeURIComponent(getVisitorId())}`;
      // 初次拉取
      fetch(`/api/notifications${qs}`)
        .then((r) => (r.ok ? r.json() : null))
        .then((d) => d && applySnapshot(d));
      // SSE 长连接
      try {
        const es = new EventSource(`/api/notifications/stream${qs ? qs : ""}`);
        es.addEventListener("snapshot", (e) => {
          try { applySnapshot(JSON.parse(e.data)); } catch {}
        });
      } catch {}
      // 轮询降级
      setInterval(() => {
        fetch(`/api/notifications${qs}`)
          .then((r) => (r.ok ? r.json() : null))
          .then((d) => d && applySnapshot(d))
          .catch(() => {});
      }, 30000);
    });
}

function esc(s) {
  return String(s ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

// ===== 统一页头/页脚 =====
function renderChrome(active) {
  const header = document.getElementById("site-header");
  if (header) {
    header.innerHTML = `
      <div class="inner">
        <a href="/" class="brand"><em>白</em>墙</a>
        <nav class="site-nav">
          <div class="bell-wrap" id="bell-wrap"></div>
          <a href="/" class="nav-link ${active === "home" ? "active" : ""}">墙上</a>
          <a href="/mine" class="nav-link ${active === "mine" ? "active" : ""}">我的</a>
          <a href="/submit" class="nav-cta">写一封</a>
        </nav>
      </div>`;
  }
  const footer = document.getElementById("site-footer");
  if (footer) {
    footer.innerHTML = `
      <div class="inner">
        <span class="font-serif">把想说的话，轻轻贴上墙。</span>
        <div style="display:flex;align-items:center;gap:16px">
          <a href="/admin">管理入口</a><span>·</span><span>© ${new Date().getFullYear()} White Wall</span>
        </div>
      </div>`;
  }
  setupBell();
}
