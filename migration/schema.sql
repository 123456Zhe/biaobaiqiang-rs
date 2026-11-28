-- 白墙 Rust 版数据库正本
-- 与 Next.js 原版（Prisma 5.22 + SQLite）生成的表结构逐列一致：
-- 表名、列名、类型、默认值、唯一约束与索引完全相同，
-- 现有生产 SQLite 数据库文件可直接被 Rust 版打开使用。
-- CREATE TABLE 使用 IF NOT EXISTS：对已有库无操作，对全新库建出与
-- Prisma db push 相同的结构。索引均为 Prisma 5.22 实际生成（已验证）的
-- 名称与列，使用 IF NOT EXISTS 保持幂等。

CREATE TABLE IF NOT EXISTS "Post" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "content" TEXT NOT NULL,
    "author" TEXT,
    "target" TEXT,
    "tag" TEXT,
    "images" TEXT NOT NULL DEFAULT '[]',
    "status" TEXT NOT NULL DEFAULT 'pending',
    "source" TEXT NOT NULL DEFAULT 'web',
    "openId" TEXT,
    "visitorId" TEXT,
    "wechatNo" INTEGER,
    "likeCount" INTEGER NOT NULL DEFAULT 0,
    "pinned" BOOLEAN NOT NULL DEFAULT false,
    "aiVerdict" TEXT,
    "aiReason" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS "Like" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "postId" INTEGER NOT NULL,
    "visitorId" TEXT NOT NULL,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS "Comment" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "postId" INTEGER NOT NULL,
    "name" TEXT,
    "content" TEXT NOT NULL,
    "status" TEXT NOT NULL DEFAULT 'pending',
    "visitorId" TEXT,
    "replyToId" INTEGER,
    "replyToName" TEXT,
    "likeCount" INTEGER NOT NULL DEFAULT 0,
    "aiVerdict" TEXT,
    "aiReason" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS "CommentLike" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "commentId" INTEGER NOT NULL,
    "visitorId" TEXT NOT NULL,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS "Notification" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "audience" TEXT NOT NULL,
    "visitorId" TEXT,
    "type" TEXT NOT NULL,
    "postId" INTEGER,
    "title" TEXT NOT NULL,
    "body" TEXT,
    "read" BOOLEAN NOT NULL DEFAULT false,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS "PushSubscription" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "endpoint" TEXT NOT NULL,
    "p256dh" TEXT NOT NULL,
    "auth" TEXT NOT NULL,
    "audience" TEXT NOT NULL,
    "visitorId" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS "SensitiveWord" (
    "word" TEXT NOT NULL PRIMARY KEY
);

CREATE TABLE IF NOT EXISTS "AdminLog" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "action" TEXT NOT NULL,
    "postId" INTEGER,
    "detail" TEXT,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS "Announcement" (
    "id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT,
    "content" TEXT NOT NULL,
    "active" BOOLEAN NOT NULL DEFAULT true,
    "createdAt" DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS "Comment_postId_status_idx" ON "Comment"("postId", "status");
CREATE INDEX IF NOT EXISTS "Comment_status_createdAt_idx" ON "Comment"("status", "createdAt");
CREATE INDEX IF NOT EXISTS "Comment_visitorId_idx" ON "Comment"("visitorId");
CREATE UNIQUE INDEX IF NOT EXISTS "CommentLike_commentId_visitorId_key" ON "CommentLike"("commentId", "visitorId");
CREATE INDEX IF NOT EXISTS "CommentLike_visitorId_idx" ON "CommentLike"("visitorId");
CREATE UNIQUE INDEX IF NOT EXISTS "Like_postId_visitorId_key" ON "Like"("postId", "visitorId");
CREATE INDEX IF NOT EXISTS "Like_visitorId_idx" ON "Like"("visitorId");
CREATE INDEX IF NOT EXISTS "Notification_audience_read_createdAt_idx" ON "Notification"("audience", "read", "createdAt");
CREATE INDEX IF NOT EXISTS "Notification_audience_visitorId_read_idx" ON "Notification"("audience", "visitorId", "read");
CREATE INDEX IF NOT EXISTS "Post_openId_createdAt_idx" ON "Post"("openId", "createdAt");
CREATE INDEX IF NOT EXISTS "Post_status_createdAt_idx" ON "Post"("status", "createdAt");
CREATE INDEX IF NOT EXISTS "Post_status_pinned_idx" ON "Post"("status", "pinned");
CREATE INDEX IF NOT EXISTS "Post_status_tag_idx" ON "Post"("status", "tag");
CREATE INDEX IF NOT EXISTS "Post_visitorId_idx" ON "Post"("visitorId");
CREATE INDEX IF NOT EXISTS "PushSubscription_audience_visitorId_idx" ON "PushSubscription"("audience", "visitorId");
CREATE UNIQUE INDEX IF NOT EXISTS "PushSubscription_endpoint_key" ON "PushSubscription"("endpoint");
