# FluxMail <version>

<一句话定位本版本；首版写客户端定位与支持平台。>

## 本次更新

### 新增

- <用户可见的新功能，按价值合并改写>

### 改进

- <体验、性能、兼容性改进>

### 修复

- <修复的问题与影响范围；无则省略本节>

### 安全

- <安全修复或安全能力；无则省略本节>

## 功能概览

<首版必须：完整列出已落地能力（协议、登录、隐私与认证、加密、发信、搜索与组织、附件、通讯录、导入导出与备份、界面与可访问性）。后续版本可保留精简版或省略。>

## 下载与安装

| 平台 | 架构 | 安装包 | 说明 |
|---|---|---|---|
| macOS | Apple 芯片（arm64） | [FluxMail-<version>-macos-arm64.dmg](https://github.com/zerx-lab/FluxMail/releases/download/v<version>/FluxMail-<version>-macos-arm64.dmg) | 打开 DMG 拖入应用程序；要求 macOS 14+ |
| macOS | Intel（x86_64） | [FluxMail-<version>-macos-x86_64.dmg](https://github.com/zerx-lab/FluxMail/releases/download/v<version>/FluxMail-<version>-macos-x86_64.dmg) | 同上 |
| Windows | x64 | [安装包](...exe) · [便携版](...zip) | 按用户安装无需管理员；Windows 10 1809+ / 11 |
| Windows | arm64 | [安装包](...exe) · [便携版](...zip) | 同上 |
| Linux | x64 | [.deb](...) · [.rpm](...) · [.tar.gz](...) | 写明 apt / dnf 安装命令 |
| Linux | arm64 | [.deb](...) · [.rpm](...) · [.tar.gz](...) | 要求 glibc 2.39+、GTK 4.14+、WebKitGTK 6.0 |

> 签名说明：macOS 已 Developer ID 签名、公证并 staple；Windows/Linux 未签名时明确提示 SmartScreen / 无签名并建议核对 SHA-256。

## SHA-256 校验

```text
<sha256>  <asset-file-name>
...
```

## 已知限制

- <仅列真实限制：未发布的平台、未签名的包、系统依赖、已知问题>

## 完整变更

- <列出本版合并的 PR / 重要 issue 链接>
- Full Changelog: https://github.com/zerx-lab/FluxMail/commits/v<version>
