---
id: macos-net-feature
kind: gotcha
summary: 根 Cargo.toml 里 nsh-platform-macos 缺 net feature(linux/windows 有);用 NSH 网络能力前先补上
anchors: [Cargo.toml]
verified: 2026-12-01
ttl_days: 90
---

## 结论
`nsh-platform-macos` 的 feature 列表里没有 `net`,而 `nsh-platform-linux` 与 `nsh-platform-windows` 有。在 macOS 上使用 NSH 网络能力(`net` 模块等)之前,必须先给它加上 `net`。

## 原因
模板按 OS 显式列 feature,macOS 一行漏了 `net`。不补则在 macOS 上网络能力不可用或编译失败。

## 如何应用
动 NSH 网络(`net` 模块)相关代码时,先看 `Cargo.toml` 三个 `nsh-platform-*` 依赖的 feature 是否对齐,缺则补上。

## 证据
`Cargo.toml` 中 `[target.'cfg(target_os = "macos")'.dependencies]` 的 feature 列表(无 `net`),对比 linux/windows 两段(有 `net`)。
