---
id: calendar-local-first
kind: decision
summary: 日历本地优先:事件存 SQLite,iTIP 邀请按 uid 镜像到账户只读邀请日历;RRULE 按事件时区墙钟展开(DST 不变),floating 按查询 zone;提醒挂 snooze 计时线程,已发键持久化;单实例编辑/删除写 override(含时间/文本/提醒),邀请支持 EXDATE 与先实例后主事件
anchors:
  - crates/fluxmail-engine/src/recurrence.rs
  - crates/fluxmail-engine/src/engine/calendar.rs
  - src/pages/calendar.rs
verified: 2026-12-25
---
- 事件存 `calendars`/`calendar_events`；`uid` 在日历内唯一，邀请在读取正文时镜像到账户的只读邀请日历，取消/回复写回状态。
- `RRULE` 按事件时区的墙钟展开（DST 前后本地时刻不变），再应用 `EXDATE` 与 `RECURRENCE-ID` 覆盖；floating 按查询 zone 读，all-day 用 UTC 日期。
- 谁能改已存在的事件,只由第一封被接受的邀请决定:组织者、其 `SENT-BY`、或该邮件证明的代发服务(Google 用 `calendar-notification@google.com` 发信,靠 `Reply-To` 指向组织者)。之后的邮件和用户的回复都不增加权限;完整规则表在 `invites.rs` 的 `permits` 文档注释。邀请事件可由用户删除,记录保留,以免重读邮件时复活。
- `jiff` 不开 `tz-system` 时 `TimeZone::system()` 静默等于 UTC;`--workspace` 构建会因 `fluxmail-mcp` 开了该特性而掩盖问题,须用 `-p fluxmail-engine` 测。
- 提醒复用 `engine/snooze.rs` 的 round 线程；已触发键持久化到 `calendar_reminder_fires`，重启不重复补发。
- 单实例编辑/删除写 `RECURRENCE-ID` override（可覆盖时间、标题、地点、描述、提醒）；`Draft.recurrence_id` 选定单实例，否则改整系列。邀请支持 `EXDATE`，实例先于主事件时存隐藏占位并在主事件到达时合并。已发提醒键写 `calendar_reminder_fires`，重启不重复；邀请日历事件在编辑器中只读，RSVP 走邮件回复。
