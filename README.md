# Rustasa

轻量化的 CasaOS 精简版，Rust 单二进制实现。只保留核心功能 + 监控 + Docker 容器面板，不含应用商店 / 在线安装镜像。

**当前版本：v0.9.0** —— WebUI 全面升级为 Material Design 3（MD3）视觉体系，温度监控改为 SSE 实时推送。
<img width="740" height="380" alt="image" src="https://github.com/user-attachments/assets/0e47a03a-3a55-4675-9fd8-654a56649062" />

## 功能

- **浏览所有文件**：根 `/` 全盘可读写；MD3 磁贴网格视图，支持上传/新建/重命名/剪切/复制/粘贴/删除；文件夹可整体打包为 **zip 下载**；每项右上角 ⋮ 菜单。
- **SMB 共享**：勾选文件夹 → 生成 `/etc/samba/smb.casa.conf` → smbd 提供局域网共享，文件角标显示"共享"；左侧导航新增**「已共享」页**，集中管理所有共享目录（打开 / 取消共享）。
- **WebDAV 共享**：同一共享通过 apache2 `mod_dav` 提供 `/dav/<name>` 访问。
- **SSH 终端**：WebSocket + 系统 ssh 通过 pty 双向转发，连接本机 `127.0.0.1:port`；带 5s 登录预检与 8s 连接看门狗。
- **温度监控（SSE 实时）**：后端每 **12 秒**采样 CPU 温度（sysfs/hwmon），存入 **600 点内存环形队列（约 2 小时历史）**，**绝不落盘/写日志/入库**；通过 **Server-Sent Events**（`/api/temperature/stream`）推送，前端顶栏 🌡 实时数值 + 悬浮面板 CPU 温度曲线图（纯 SVG 绘制，零图表库）。传感器缺失时容错显示 `--`，绝不崩溃。
- **顶栏系统状态**：温度 / CPU / 内存 / 存储 / 网速五个极简状态项，hover 弹出 MD3 浮层——CPU/内存带 Top 进程表（读 `/proc` 聚合），存储为纵向磁盘卡片（系统盘/数据盘徽章 + 进度条），网络含各网卡实时速率。
- **Docker 容器面板**：挂载 docker.sock，列出容器，可 start/stop/restart，支持一键升级（按需唤醒 Watchtower 单次运行，完成即自动退出，无常驻后台；CLI 与 compose 部署的容器均适用）；**详情为右侧滑出的 MD3 Side Sheet**（网络模式/IP/端口映射/卷映射/**容器实际占用空间**等）；**容器 WebUI 导航**——点击容器名直接跳转其 WebUI，内网优先、不通自动回落域名，地址在弹窗中自定义并持久化；并可查看本机 Docker 镜像（同一镜像多标签合并为一行，标注 used/unused，未使用镜像可删除）。
- **明暗双主题**：MD3 tonal palette 由品牌蓝 `#5b9dff` 生成明/暗两套完整色彩令牌，右上角一键切换，`localStorage` 记忆。

## UI 设计思路与原则（MD3 落地）

> 设计语言遵循 Material Design 3，但做了**桌面优先的轻量化裁剪**——无任何前端框架、无图标字体、无图表库。

### 设计原则

1. **纯 CSS Design Tokens**：全部颜色/形状/字体/阴影以 CSS 变量定义（primary/secondary/tertiary/error 四组 role + surface-container 五阶 + state layer）。种子色即品牌蓝 `#5b9dff`，明暗两套 tonal palette **由算法推导而非简单反色**；切换主题 = 换 `<html data-theme>`，整组变量瞬间替换，零重渲染。
2. **macOS 顶栏 + 沉浸式大画布**：56px 圆角顶栏承载 Logo / 面包屑 / 全局状态；主内容区占 >85% 视野。全局状态"图标 + 数字"极简呈现，详情收纳进 hover 浮层——常用信息一步可达，常驻界面保持干净。
3. **MD3 Navigation Rail**：左侧 88px 导航（胶囊 active 态 + 小字标签），文件 / 终端 / Docker / 已共享 / 关于本机。
4. **层次靠色阶与高程，不画分割线**：页面背景 `surface-dim`，模块 `surface`，主画布 `surface-container-low`，弹层 `surface-container-high` + elevation-3 阴影；弹层出现时 Scrim 半透明压暗背景，"纸浮在暗背景上"的前后景对比明确。
5. **轻动效**：state layer 变色 / ripple（450ms）/ 弹层位移 ≤220ms；无大面积 blur、无持续动画（温度曲线除外——静态 SVG，数据到了才重绘）。
6. **图标 = 内联 SVG symbols**：Material Symbols Outlined 风格统一（24 栅格、1.8 线宽），全站一套 `<symbol>` 复用，不引入图标字体。
7. **数据真实**：界面所有数字来自后端 API（5s 轮询 `/v1/hardware` + SSE 温度流），无任何写死的假数据。

### 令牌清单

| 类别 | 令牌 |
|---|---|
| Color roles | primary / secondary / tertiary / error（各含 on / container / on-container） |
| Extended | success、warning（MD3 无语义绿/黄，作扩展令牌） |
| Surface | surface-dim、surface、surface-container-lowest/low/(base)/high/highest、on-surface(-variant) |
| Line | outline、outline-variant、inverse-surface、scrim |
| State | `--state` / `--state-strong`（hover/pressed 叠加层） |
| Shape | 4 / 8 / 12 / 16 / 28 / full |
| Type | headline 22 / title-lg 16 / body-lg 15 / body-md 13.5 / label-lg 13 / label-md 11.5 |
| Elevation | elev-1（模块）/ elev-2（悬浮卡）/ elev-3（弹层） |

## 端口

| 服务 | 端口 |
|---|---|
| WebUI / API | 8084 |
| SMB | 445 |
| NetBIOS | 137/138/139 |
| WebDAV | 8081 |

## 构建

GitHub Actions（`.github/workflows/docker-build.yml`）在 `main` 分支 push 时自动构建 `linux/arm64,linux/amd64` 双架构镜像并推送到 GHCR；**打 `v*` 标签（如 v0.9.0）时额外产出对应版本镜像**，镜像元数据含版本号（`org.opencontainers.image.version`），且版本号编译期注入程序（关于本机可见）：

```
ghcr.io/molodye/rustasa:latest   # 始终指向最新
ghcr.io/molodye/rustasa:v0.9.0   # 版本镜像（打 tag 自动产出，可随时回滚）
```

> 首次构建完成后需做一次性设置：GitHub 网页 → 右上角头像 → **Packages** → `rustasa` → **Package settings** → **Change visibility → Public**。之后任意机器即可免登录 `docker pull`。

## 运行（NanoPi T4）

```bash
docker run -d \
  --name rustasa \
  --privileged \
  --network host \
  -v /:/host \
  -v /var/run/docker.sock:/var/run/docker.sock \
  -v rustasa-data:/var/lib/rustasa \
  -p 8084:8084 \
  -p 8081:8081 \
  -p 445:445 \
  ghcr.io/molodye/rustasa:v0.9.0
```

> **端口映射说明**：内部端口固定（WebUI 8084 / WebDAV 8081 / SMB 445），外部端口可按需修改——例如宿主 8084 被占用时改 `-p 50001:8084`，然后访问 `http://IP:50001` 即可。SMB 端口一般不建议改（Windows/macOS 默认连 445）。
>
> 需以 root / `--privileged` 运行，以便管理 smbd、apache2 和访问宿主文件。
> 宿主机需已运行 sshd（端口如 22）供 SSH 终端连接。

- **挂载 `/` 到 `/host` 为读写**：文件浏览器可读写全盘，包括系统目录和所有已挂载的硬盘/固态硬盘；新挂载的盘会自动出现，无需修改任何配置。
- apache2（WebDAV）**只监听 8081**，不占宿主机 80 端口。
- 数据卷 `rustasa-data` 持久化共享记录（shares.json）与容器 WebUI 地址（webui.json），重建容器不丢。
- **温度数据只在内存**：环形队列随容器重建清零，属设计行为（不落盘、不磨损 SD/eMMC）。
- 版本镜像：`ghcr.io/molodye/rustasa:<版本>`（如 `v0.9.0`），`docker inspect` 元数据含版本号；回滚时把 tag 换成旧版本号即可。

## 项目结构

```
src/
  main.rs           # 启动, 0.0.0.0:8084；拉起温度采样任务(12s)
  state.rs          # CasaOS 兼容响应 Result{success,message,data}
  api/
    router.rs       # 路由 + AppState(共享列表 / WebUI 地址表)
    file.rs         # 文件浏览/编辑/上传/下载(含文件夹 zip)/复制/移动/删除/新建
    share.rs        # SMB + WebDAV 共享管理
    webui.rs        # 容器 WebUI 地址映射(持久化 webui.json)
    ssh.rs          # SSH 终端(系统 ssh + pty + WebSocket, ConnectTimeout=5)
    monitor.rs      # CPU/RAM/磁盘采集 + 温度环形队列(600点) + SSE 推送 + 进程占用
    docker.rs       # Docker 容器/镜像面板 (docker CLI, inspect 附带占用空间)
  service/
    shares.rs       # smb.conf / dav.conf 配置生成与重载
ui/index.html       # MD3 单页 WebUI（纯 CSS tokens / 内联 SVG 图标 / SSE 温度曲线）
Dockerfile          # 多阶段构建（ARG VERSION 注入镜像版本元数据与程序版本号）
.github/workflows/  # CI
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
- **opencode（GLM 驱动，代码审查 / 质量把关 / v0.9 UI 落地）**：逐行审查全部代码，并对照官方文档核查第三方 API 的真实性；定位出 axum 路由语法、tokio Stream、WebSocket Clone 等编译错误，以及 Samba 配置未生效、WebDAV 端口冲突、磁盘容量统计、网速字段偏移等功能缺陷；给出修复方案并修订部署命令与文档；完成 MD3 视觉体系在真实 WebUI 的落地（设计令牌 / 温度 SSE / 已共享页 / 容器详情抽屉）。

全部代码由 AI 编写：**DeepSeek** 完成初版与迭代实现，**opencode** 负责审查把关、修正与 v0.9 UI 落地；**molodye** 负责需求定义、决策与验证。

感谢 [CasaOS](https://github.com/IceWhaleTech/CasaOS) 的设计思路（见上文"致谢 / 参考"）。
