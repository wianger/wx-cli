<div align="center">

# wx-cli

**从命令行查询本地微信数据**

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache%202.0-blue.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows-lightgrey.svg)](#安装)
[![Rust](https://img.shields.io/badge/built%20with-Rust-orange.svg)](https://www.rust-lang.org)

会话 · 聊天记录 · 搜索 · 联系人 · 群成员 · 收藏 · 朋友圈 · 公众号文章 · 图片和语音导出

</div>

---

## AI Agent Skill

通过 [skills CLI](https://github.com/vercel-labs/skills) 一键安装到 Claude Code、Cursor、Codex 等 agent：

```bash
npx skills add wianger/wx-cli
```

或全局安装：

```bash
npx skills add wianger/wx-cli -g
```

安装后 agent 会自动读取 `SKILL.md`，了解如何安装和调用 wx-cli。

源码与发布仓库：[wianger/wx-cli](https://github.com/wianger/wx-cli)。

---

## 特性

- **零依赖安装** — 单一可执行文件，双击安装器装完；只有导出微信 wxgf 格式的图片时需要另装 ffmpeg
- **直接读加密库** — 每条命令用 SQLCipher 只读打开微信的加密数据库，不在磁盘上留解密副本，也没有后台进程
- **AI 友好** — `history` / `search` / `new-messages` / `members` / `sns` / `biz-articles` 数据可能不完整时，结果里会带 `warning`；`search` / `contacts` / `sessions` / `sns` / `new-messages` / `favorites` / `biz-articles` 被 `-n` 截断时带 `"truncated": true`
- **完全本地** — 数据不出本机，实时解密，无需全量预解密

---

## 安装

从 [Release](https://github.com/wianger/wx-cli/releases/latest) 下载 `wx-setup.exe`，双击安装，然后重新打开终端。安装器没有数字签名，如果 Windows 提示“已保护你的电脑”，点“更多信息”→“仍要运行”。想核对下载的文件没被改动，可以对比 Release 里的 `wx-setup.exe.sha256` 和 `Get-FileHash wx-setup.exe` 的结果。

更新：下载新的 `wx-setup.exe` 再双击一次。卸载：在 Windows 设置的“应用”里卸载 wx，会同时删除配置和密钥。

只支持 Windows 版微信 4.x。

### 从源码构建

```powershell
git clone https://github.com/wianger/wx-cli.git
cd wx-cli
cargo build --release --locked
# 把 target\release\wx.exe 放到 PATH 里的目录
```

---

## 快速开始

### 初始化（只需一次）

保持微信运行并已登录，以管理员身份运行 PowerShell：

```powershell
wx init
```

之后日常查询不需要管理员，也不要求微信一直开着。

### 验证

```powershell
wx --version
wx sessions
```

能看到最近会话即表示正常。

若查询结果里有 `warning`（分片没有密钥或密钥已失效），或报错说某个库的密钥已失效，先在微信里打开相关聊天，再用管理员 PowerShell 运行：

```powershell
wx init
```

---

## 命令

### 消息

```bash
wx sessions                                      # 最近 20 个会话
wx sessions --unread                             # 有未读消息的会话
wx sessions --unread --filter private,group      # 只看真人未读（过滤公众号/折叠入口）
wx new-messages                                  # 上次检查后的新消息（增量）
wx history "张三"                                # 最近 50 条记录
wx history --since 2026-04-15                     # 不写名字：会话列表里所有聊天的消息按时间排在一起
wx history "张三" -n 2000                        # 拉更多历史消息
wx history "张三" -n 2000 -o chat.txt            # 存成文件
wx history "AI群" --since 2026-04-01 --until 2026-04-15
wx search "关键词"                               # 全库搜索
wx search "关键词" -n 500                        # 放宽搜索结果条数
wx search "会议" --in "工作群" --since 2026-01-01
```

`history` 不写名字时只查会话列表里的聊天；在微信里从会话列表删掉的聊天，消息还在本地，要写名字查。

`history` / `search` 都支持 `-n` / `--limit` 指定条数。默认值只是为了避免一次性输出过多消息，不是硬上限。

会话/消息输出里都带 `chat_type` 字段，取值为 `private` / `group` / `official_account` / `folded`。`official_account` 涵盖公众号、订阅号、服务号及 `mphelper` / `qqsafe` 等系统通知；`folded` 对应微信里的"订阅号消息""服务号"和"折叠的群聊"三个聚合入口。

群聊里的 `last_sender` 和 `sender` 会优先使用群昵称（群名片）。如果本地数据库里没有对应群昵称，则回退到联系人备注、微信昵称或 username。你自己发的消息显示你的微信名，文字输出里名字后面带“（我）”，JSON 里看 `is_self`。

`history` / `search` / `new-messages` 的每条消息都带：

- `type`：消息类型的英文名，和 `--type` 的写法一致（`text` / `image` / `voice` / `video` / `appmsg` …，不认识的是 `type_<编号>`）；链接、文件这类再带 `appmsg_type`
- `is_self`：是不是本机账号发的；`null` 表示无法确定。自己发的消息显示你的微信名，判断是不是你发的要看它，不要看显示名
- `sender_username`（只有群聊）：发送者的 wxid，用来区分两个昵称同名的成员；解析不到时不输出

有消息分片缺密钥，或查到的消息明显比会话列表旧时，结果里会带 `warning`（同时显示在 stderr），说明原因和要运行的命令。

引用消息会在 `history` / `search` / `new-messages` 输出中显示当前回复和被引用原文：

```text
[引用] 当前回复
  ↳ 发送者: 被引用内容
```

`--type link` 只要链接，`--type file` 只要文件；`--type appmsg` 包含链接、文件、合并聊天记录和引用消息等所有变体。搜索时也会匹配解压后可见的引用原文。

### 朋友圈

```bash
wx sns                                        # 最近的朋友圈
wx sns "关键词"                               # 搜索正文
wx sns --user "张三" --since 2026-04-01       # 只看某个人的
wx sns --notifications                        # 别人给你的点赞和评论
```

只有在电脑微信里刷到过的朋友圈才查得到。结果里的 `latest_local_post` 是本地最新一条的时间（本地没有朋友圈时为空），超过一天或本地没有时会给出 `warning`。

### 公众号文章

公众号文章推送存在独立的 `biz_message_*.db` 分片，用 `biz-articles` 单独查：

```bash
wx biz-articles                                   # 最近 50 篇
wx biz-articles -n 200                            # 更多
wx biz-articles --account "返朴"                  # 限定公众号（名称模糊匹配）
wx biz-articles --since 2026-05-01 --until 2026-05-10
wx biz-articles --unread                          # 仅有未读的公众号，每号取最新 1 篇
wx biz-articles --json | jq '.articles[].url'     # 下游消费 URL
```

每条返回：`account` / `account_username` / `title` / `url` / `digest` / `cover_url` / `time` / `timestamp`（发布时间）/ `recv_time`（收到时间）。多图文推送会展开成多行。

### 图片和语音

聊天记录里的图片和语音带有 `attachment_id`，用它导出：

```bash
wx history "张三" --type image -n 20          # 只看图片（语音用 --type voice）
wx extract <attachment_id> -o photo.jpg
wx extract <attachment_id> -o voice.wav
wx extract <attachment_id> -o photo.jpg --overwrite   # 目标文件已存在时覆盖（默认不覆盖、报错）
```

图片需要在微信里看过（本地有文件），只支持微信 4.x 的 V2 格式 `.dat`。微信自己的 wxgf 格式会用 ffmpeg 转成 jpg；没装 ffmpeg 时导出原文件并说明。语音存成 wav。

第一次导出图片要微信在运行：先在电脑微信里点开一张没看过大图的图片，马上运行 `wx extract`（图片密钥只在微信刚加载图片时短暂留在内存里，点开看过的图片用的是缓存，不一定有）。找到后存进 `~/.wx-cli/image_keys.json`，以后不用再点。

### 收到的文件和视频

文件消息和视频消息的 `file` 是它在本地的完整路径（视频是 mp4），可以直接打开；`null` 表示本地没有（没下载或已清理）。只看文件用 `wx history "张三" --type file`，只看视频用 `--type video`。

### 联系人 & 群组

```bash
wx contacts                  # 联系人列表
wx contacts --query "李"     # 按名字搜索（备注、微信名、username 都行）
wx members "AI交流群"        # 群成员列表
```

`wx members --json` 返回的成员字段包括：

- `username`：微信内部 username
- `display`：用于展示的名称，优先使用群昵称
- `contact_display`：联系人备注或微信昵称
- `group_nickname`：群昵称；本地没有记录时为空字符串
- `is_owner`：是否群主

### 收藏

```bash
wx favorites                          # 全部收藏
wx favorites --type image             # 按类型筛选（text/image/voice/video/article/file/chat/note/miniprogram）
wx favorites --query "关键词"         # 搜索收藏内容
```

### 输出格式

默认每条一行纯文本，方便人和 AI 阅读；程序需要完整字段时加 `--json`：

```bash
wx sessions --json
wx search "关键词" --json | jq '.results[0].content'
wx new-messages --json
```

---

## 架构

每条命令都是独立的进程：读 `~/.wx-cli` 里的配置和密钥，用 SQLCipher 只读打开微信的加密库，读一遍联系人，查完就退出。没有后台进程，不复制、不解密出明文库；`~/.wx-cli` 里只存配置（`config.json`）、数据库密钥（`all_keys.json`）、图片密钥（`image_keys.json`）和 new-messages 的进度（`last_check.json`）。

```
~/.wx-cli/
├── config.json       # 配置（微信数据目录）
├── all_keys.json     # 数据库密钥，不要分享
├── image_keys.json   # 图片密钥，不要分享
└── last_check.json   # new-messages 看到哪里了
```

---

## 原理

微信 4.x 使用 SQLCipher 4 加密本地数据库（AES-256-CBC + HMAC-SHA512，页级 raw key）。每个 DB 有独立的 32-byte AES key；密钥在微信进程打开 DB 时出现在内存中。

- **首次**：`wx init`（管理员）— 扫 `Weixin.exe` 进程内存里异或混淆过的 `x'<key><salt>'`，逐个试着用 SQLCipher 打开对应的库来验证，写入 `~/.wx-cli/all_keys.json`
- **补齐 / 新分片**：再运行一次 `wx init`，已有的有效密钥会保留

之后每条命令用 SQLCipher 直接只读打开加密库。

---

## 常见问题

| 问题 | 处理 |
|------|------|
| 有 `warning`，或报错说密钥已失效 | 在微信里打开相关聊天，再用管理员 PowerShell 运行 `wx init` |
| `wx --version` 偏旧 | 下载新的 `wx-setup.exe` 再安装一次 |

---

## 致谢

本项目受 [ylytdeng/wechat-decrypt](https://github.com/ylytdeng/wechat-decrypt) 启发，在其基础上进行了重新设计与实现。感谢原作者的研究与探索。

---

## 免责声明

本工具仅用于学习和研究目的，用于解密**自己的**微信数据。请遵守相关法律法规，不得用于未经授权的数据访问。
