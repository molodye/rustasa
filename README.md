# Rustasa


轻量化的类CasaOS容器，Rust 单二进制实现的轻NAS 管理面板。功能更加纯粹，核心是局域网文件共享；无数据库、无外部服务依赖，一个容器跑起全部功能。

**功能一览**：文件管理 · SMB/WebDAV 共享 · Docker 容器面板 · 宿主机软件管理 · SSH 网页终端 · 温度/CPU/内存/磁盘监控 · 通知中心 · 单用户账号体系·支持RISC-V

**当前版本：v1.0.0** 🎉 正式版。功能定版：此后本仓库进入维护态（只修 bug，不加功能）。v1.0.0 收尾改动：文件页权限三色标识（数据区/白名单/只读/黑名单四类，文件夹三色 + 锁/铅笔/叉角标）、**黑名单文件放开浏览与下载**（仅写入类操作仍受保护）、亮色主题定稿「青瓷白」。详细变更见 `RELEASE_NOTES_v0.11.md` 顶部。本次版本后续不再新增任何功能，只做debug和界面优化。本项目核心目的是做轻量化的nas面板，替代casaos，同时可以避免安装portainer。后续新增的功能全部在Rustas项目上。
<img width="2234" height="1149" alt="界面展示" src="https://github.com/user-attachments/assets/be8cd88e-c914-47ff-95d3-a8fa023e7c3d" />

## 目录

- [功能](#功能)
  - [文件管理](#-文件管理)
  - [共享](#-共享)
  - [Docker 容器面板](#-docker-容器面板)
  - [软件面板（宿主机应用）](#-软件面板宿主机应用)
  - [SSH 网页终端](#-ssh-网页终端)
  - [监控](#-监控)
  - [通知中心](#-通知中心)
  - [账号体系（单用户）](#-账号体系单用户)
  - [界面](#-界面)
- [在线样板间](#-在线样板间)
- [快速开始](#快速开始)
- [端口](#端口)
- [构建](#构建)
- [设计原则](#设计原则)
- [项目结构](#项目结构)
- [致谢 / 参考](#致谢--参考)
- [项目分工与致谢](#项目分工与致谢)
- [许可](#许可)

## 功能

### 📁 文件管理
- 全盘读写：根 `/` 全盘可访问，包括系统目录和所有已挂载的硬盘/固态硬盘，新盘接入自动出现，零配置
- **权限三层模型**：黑名单（shadow/`.ssh`/密钥类文件，看都不行）→ 系统保护区（`/etc` `/usr` `/var` `/boot` 等只可看和下载）→ 数据区（其余一切自由读写）；保护区内的路径可加入**可编辑区**（关于本机页管理，默认已开放 `/etc/apt/sources.list(.d)`）开放写删
- 数据区内的密钥文件（`*.pem/*.key` 等）不可读但**可删除**——你自己的文件不会被卡住
- 根目录 `/` 只可浏览，永不可删改；目录不会复制/移动进自身；挂载点不可整体删除
- 删除进**回收站**（`.rustasa-trash`，30 天自动清理；系统区删除被拦截不走回收站）
- MD3 磁贴网格视图，支持上传 / 新建 / 重命名 / 剪切 / 复制 / 粘贴 / 删除；保护区顶栏写按钮置灰提示，面包屑声明当前区域状态，行内只标 ✏️/🚫 例外
- 文件夹一键打包为 **zip 下载**（纯 Rust deflate，容量上限保护）
- 每项右上角 ⋮ 菜单；顶栏可直接「共享当前目录」

### 🔗 共享
- **SMB**：勾选文件夹即生成共享，Windows / macOS / 手机文件管理器通过 `\\主机名\共享名` 直接访问；「已共享」页集中管理（含只读开关）；专用账号 `nas`——**与 WebUI 管理员密码自动同步**（改 WebUI 密码即同步 SMB，升级后首次登录自动补齐），也可 `docker exec -it rustasa rustasa reset-smb` 单独重置；新建文件 0664 / 新建目录 2775（setgid），应用容器 `PGID=1001` 即可协作
- **WebDAV**：同一共享自动通过 `http://主机:8081/dav/<名称>` 提供，apache2 托管，**Basic 认证（用户 `dav`，密码同 WebUI）**，只监听 8081 不占 80 端口；只读共享在 DAV 侧同样只读
- **共享安全**：仅数据区目录可共享（系统区/黑名单路径/软链逃逸一律拒绝）；共享名限字母数字点下划线连字符；配置经 `testparm` / `configtest` 校验后生效，坏共享不拖垮其他共享；重建容器后共享自动恢复

### 🐳 Docker 容器面板
- 容器列表：运行状态 / 启停 / 重启
- **一键升级**：按需唤醒 Watchtower 单次运行，完成自动退出（CLI 与 compose 部署的容器均适用）
- **容器删除**：`docker rm` 不带 `-v`——bind 挂载目录与命名卷数据原地保留，删除可回退
- **备份配置**：一键导出全部容器完整配置（inspect JSON 存入数据卷，只备配置不备数据）
- **详情**：右侧滑出面板，含网络模式 / IP / 端口映射 / 卷映射 / 容器实际占用空间
- **WebUI 导航**：点容器名直达其 WebUI（内网优先，不通自动回落），地址可自定义并持久化
- 镜像列表：同镜像多标签合并显示，标注 used/unused，未使用镜像可删除

### 📦 软件面板（宿主机应用）
- 按**「我安装的都显示，只显示软件不显示组件」**分类宿主 dpkg 包，六层判定：用户指定 > 系统核心（Essential/required）> 内置应用表（80+ NAS 应用）> 系统基础设施表 > 服务单元 > 其余
- **应用区**：运行状态 / 运行时长 / 监听端口归属，支持启动 / 停止 / 重启 / 升级 / 备份配置 / 卸载 / 打开 WebUI
- **系统组件区**：默认折叠只读，可展开查看并「加入我的应用」解锁操作；应用详情可「不是我装的」移入
- 手动指定持久化在数据卷（容器重建不丢）；损坏自动降级，绝不崩溃
- **安全双保险**：系统组件操作一律 403；核心包（libc6 等）即使被误指定也禁止卸载
- 数据安全：卸载 = 先备份配置再 `apt-get purge`，`/var/lib` 数据目录自动转移保留，用户数据永不删除
- 新装带服务的软件（如 `apt install unbound`）自动出现在应用区，无需任何配置

### 🖥 SSH 网页终端
- 浏览器内直达宿主机 shell，WebSocket + 系统 ssh 双向转发
- 连接预检 + 断线看门狗

### 🌡 监控
- **顶栏实时状态**：温度 / CPU / 内存 / 存储 / 网速，hover 弹出详情浮层
- **温度**：每 12 秒采样，600 点环形队列（约 2 小时历史），SSE 推送，纯 SVG 曲线零图表库
- **CPU / 内存**：Top 进程列表；**存储**：磁盘卡片 + 使用率进度条（系统盘 / 数据盘徽章）；**网络**：各网卡实时速率
- **关于本机**：系统 / 内核 / Docker 版本 / 主机 IP 一览

### 🔔 通知中心
- 后台每 30 秒比对容器与软件运行状态：**意外停止**立即弹出报警（点「知道了」关闭），恢复记灰色消息
- **系统级告警**：磁盘水位 ≥92%（<85% 复位）、CPU 温度 ≥85°C（<75°C 复位），滞回防刷屏
- 所有操作留痕（容器删除 / 配置备份 / 软件卸载含数据保留路径）；同目标反复崩溃自动折叠 ×N
- 历史 50 条持久化到数据卷；顶栏 🔔 未读红点，SSE 实时推送

### 👤 账号体系（单用户）
- 首次打开强制创建管理员（argon2id 哈希，绝不落明文），自动登录
- 7 天滑动会话，HttpOnly Cookie；同 IP 连续错 5 次锁 5 分钟防爆破
- 忘记密码（宿主机一条命令自救）：

```bash
docker exec -it rustasa rustasa reset-password
```

交互式重置，旧密码与全部会话立即作废；新密码直接回车 = 自动生成 12 位随机密码。

### 🎨 界面
- Material Design 3 设计语言，明暗双主题一键切换（tonal palette 算法推导，非简单反色）
- 零框架 / 零图表库 / 零图标字体：纯 CSS Design Tokens + 内联 SVG symbols
- 桌面优先轻量裁剪：macOS 式顶栏 + 88px Navigation Rail + 沉浸式画布

![界面展示](界面展示.png)

一款为家用/小型 NAS 打造的轻量管理面板：文件管理、SMB/WebDAV 共享、Docker 容器、宿主软件管理、监控告警，一个容器全部搞定。单二进制 Rust 实现，零外部依赖，老设备也能流畅跑。

## 🖥 在线样板间

根目录的 `preview_index.html` 是**无需部署的界面样板间**——正式 UI 原页 + 演示数据层（拦截网络请求喂假数据），无后端、无业务逻辑，双击即可离线体验全部页面：

- 默认以晨空粉蓝主题打开，顶栏按钮可循环切换 暗 / 亮 / 蓝 三主题
- 文件管理、Docker 面板、软件搜索、监控波动、通知推送、SSH 终端演示会话
- 部分操作（建目录/共享/容器启停等）会真的改动演示数据，模拟真实使用

## 快速开始

```bash
docker run -d \
  --name rustasa \
  --privileged \
  --network host \
  --pid=host \
  -v /:/host \
  -v /var/run/docker.sock:/var/run/docker.sock \
  -v rustasa-data:/var/lib/rustasa \
  -v rustasa-samba:/var/lib/samba \
  ghcr.io/molodye/rustasa:latest
```

打开 `http://主机IP:8084`，首次访问创建管理员账号。

> **参数说明**
> - `--privileged` + `--network host`：管理 smbd / apache2 / Docker，并直接监听宿主端口（WebUI 8084 / WebDAV 8081 / SMB 445，无需 `-p` 映射）
> - `-v /:/host`：文件管理与软件面板的数据来源（读写全盘）
> - `--pid=host`：软件启停（nsenter 进宿主 systemd）与 CPU/内存 Top 进程依赖它
> - `rustasa-data` 数据卷：账号凭据、共享记录、WebUI 地址、软件分类、文件策略，**重建容器不丢**
> - `rustasa-samba` 卷：SMB 账号数据库，重建容器后 `nas` 密码依然有效
> - 宿主机需已运行 sshd 供 SSH 终端连接

**镜像标签**：

```
ghcr.io/molodye/rustasa:latest    # 始终最新
ghcr.io/molodye/rustasa:v0.10.4   # 版本镜像，可随时回滚
```

> 首次拉取前需一次性设置：GitHub → Packages → `rustasa` → Package settings → **Public**。

## 端口

| 服务 | 端口 |
|---|---|
| WebUI / API | 8084 |
| WebDAV | 8081 |
| SMB | 445 |
| NetBIOS | 137/138/139 |

## 构建

GitHub Actions 自动构建 `linux/arm64, linux/amd64, linux/riscv64` 三架构镜像并推送 GHCR；打 `v*` 标签时额外产出版本镜像，版本号编译期注入（关于本机可见）。

## 设计原则

- **数据安全第一**：容器删除 / 软件卸载永远不碰用户数据；配置类操作只备配置
- **单二进制 + 单文件 UI**：Rust axum 后端 + 单 HTML 前端，无 Node 构建链
- **纯文件读采集**：监控数据全部来自 `/proc`、`/sys`、dpkg 数据库的只读访问，零守护进程
- **温度数据只在内存**：环形队列随容器重建清零，属设计行为（不落盘、不磨损 SD/eMMC）

## 项目结构

```
src/
  main.rs           # 入口：CLI 分发 / 启动 0.0.0.0:8084
  state.rs          # CasaOS 兼容响应 Result{success,message,data}
  api/
    router.rs       # 路由 + 认证中间件
    file.rs         # 文件浏览/编辑/上传/下载(zip)/批量操作
    share.rs        # SMB + WebDAV 共享管理
    software.rs     # 软件面板：dpkg 解析 + 进程/端口归属 + 服务操作
    software_policy.rs  # 应用/系统组件分类策略（纯函数 + 单元测试）
    docker.rs       # Docker 容器/镜像面板
    monitor.rs      # 硬件采集 + 温度环形队列 + SSE
    notify.rs       # 通知中心：状态比对 + 告警 + SSE
    auth.rs         # 单用户账号：argon2id / 会话 / 防爆破
    ssh.rs          # SSH 网页终端
    webui.rs        # 容器 WebUI 地址映射
  service/
    shares.rs       # smb.conf / dav.conf 生成与重载
ui/index.html       # MD3 单页 WebUI
Dockerfile          # 多阶段构建
.github/workflows/  # CI（三架构镜像构建）
```

## 致谢 / 参考

Rustasa 是独立开发的轻量化工具，使用 Rust 从零实现，**未复制 CasaOS 的任何源代码**。

以下交互方式与实现思路参考并致敬了 [CasaOS](https://github.com/IceWhaleTech/CasaOS)：

- 文件浏览交互、根目录可读写的逻辑
- 共享文件夹"共享"角标的交互方式
- SMB 共享（生成 smb.casa.conf 并重载 smbd）的配置方案
- SSH 终端（WebSocket + 伪终端）的交互
- CPU / 内存监控的展示方式
- `{ success, message, data }` 响应格式约定

CasaOS 使用 Apache-2.0。Rustasa 亦采用 Apache-2.0，本工具为独立的轻量化精简版，并非 CasaOS 官方项目。

## 项目分工与致谢

本项目由"需求提出方"与两个 AI 协作完成：

- **molodye（需求提出 / 产品方向）**：提出"轻量化 CasaOS 精简版"构想；确定技术路线（Rust 优先、轻量高效）；明确功能范围（文件管理 / SMB+WebDAV 共享 / SSH 终端 / CPU+存储+网速监控 / Docker 容器与镜像面板）；确定全盘可读写等关键设计决策；完成 GitHub Actions 镜像构建与 NanoPi T4 实机测试。
- **DeepSeek（初版代码实现 / UI 设计顾问）**：编写项目初版全部代码——Rust 后端（文件 / 共享 / SSH / 监控 / Docker 模块）、轻量单页 WebUI、Dockerfile 与 GitHub Actions CI；并根据审查意见完成多轮迭代修复（SSH 终端重构、共享持久化、镜像面板等）；参与 MD3 样板间的信息架构评审（存储上顶栏 / 抽屉内容剥离等）。
- **opencode（GLM 驱动，代码审查 / 质量把关 / v0.9 UI 落地 / v0.10 账号体系与软件面板）**：逐行审查全部代码，并对照官方文档核查第三方 API 的真实性；定位出 axum 路由语法、tokio Stream、WebSocket Clone 等编译错误，以及 Samba 配置未生效、WebDAV 端口冲突、磁盘容量统计、网速字段偏移等功能缺陷；给出修复方案并修订部署命令与文档；完成 MD3 视觉体系在真实 WebUI 的落地（设计令牌 / 温度 SSE / 已共享页 / 容器详情抽屉）；实现 v0.10 单用户账号体系（argon2id / 会话 / CLI 重置）与宿主软件一览面板（dpkg + 进程端口精确归属）。

全部代码由 AI 编写：**DeepSeek** 完成初版与迭代实现，**opencode** 负责审查把关、修正与 v0.9 UI 落地；**molodye** 负责需求定义、决策与验证。

感谢 [CasaOS](https://github.com/IceWhaleTech/CasaOS) 的设计思路（见上文"致谢 / 参考"）。

## 许可

Apache-2.0
