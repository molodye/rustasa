# Rustasa

轻量化的 CasaOS 精简版，Rust 单二进制实现。只保留三个核心功能 + 监控 + Docker 容器面板，不含应用商店 / 在线安装镜像。

## 功能

- **浏览所有文件**：根 `/` 全盘可读写；磁贴网格视图，支持上传/新建/重命名/剪切/复制/粘贴/删除/重命名；文件夹可整体打包为 **zip 下载**；每项右上角 ⋮ 菜单。
- **SMB 共享**：勾选文件夹 → 生成 `/etc/samba/smb.casa.conf` → smbd 提供局域网共享，文件角标显示"共享"。
- **WebDAV 共享**：同一共享通过 apache2 `mod_dav` 提供 `/dav/<name>` 访问。
- **SSH 终端**：WebSocket + 系统 ssh 通过 pty 双向转发，连接本机 `127.0.0.1:port`。
- **存储卡片**：文件页下方按磁盘展示（挂载几个显示几个），区分**系统盘/数据盘**，进度条 + 已用/剩余/总容量。
- **CPU/RAM 监控**：3 秒刷新；CPU 卡显示**温度**，RAM 卡显示总容量；点击卡片展开 **Top10 进程**占用（读 `/proc` 聚合，无 htop 依赖）。
- **Docker 容器面板**：挂载 docker.sock，列出容器（图标），可 start/stop/restart，支持一键升级（按需唤醒 Watchtower 单次运行，完成即自动退出，无常驻后台；CLI 与 compose 部署的容器均适用）；**详情为类 Excel 表格**（网络模式/IP/端口映射/卷映射等）；**容器 WebUI 导航**——点击容器名直接跳转其 WebUI，内网优先、不通自动回落域名，地址在弹窗中自定义并持久化；并可查看本机 Docker 镜像（标注 used/unused）。

## 端口

| 服务 | 端口 |
|---|---|
| WebUI / API | 8084 |
| SMB | 445 |
| NetBIOS | 137/138/139 |
| WebDAV | 8081 |

## 构建

GitHub Actions（`.github/workflows/docker-build.yml`）在 `main` 分支 push 时自动构建 `linux/arm64,linux/amd64` 双架构镜像并推送到 GHCR；**打 `v*` 标签（如 v0.7）时额外产出对应版本镜像**，镜像元数据含版本号（`org.opencontainers.image.version`）：

```
ghcr.io/molodye/rustasa:latest   # 始终指向最新
ghcr.io/molodye/rustasa:v0.7     # 版本镜像（打 tag 自动产出，可随时回滚）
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
  ghcr.io/molodye/rustasa:v0.7
```

> **端口映射说明**：内部端口固定（WebUI 8084 / WebDAV 8081 / SMB 445），外部端口可按需修改——例如宿主 8084 被占用时改 `-p 50001:8084`，然后访问 `http://IP:50001` 即可。SMB 端口一般不建议改（Windows/macOS 默认连 445）。
>
> 需以 root / `--privileged` 运行，以便管理 smbd、apache2 和访问宿主文件。
> 宿主机需已运行 sshd（端口如 22）供 SSH 终端连接。

- **挂载 `/` 到 `/host` 为读写**：文件浏览器可读写全盘，包括系统目录和所有已挂载的硬盘/固态硬盘；新挂载的盘会自动出现，无需修改任何配置。
- apache2（WebDAV）**只监听 8081**，不占宿主机 80 端口。
- 数据卷 `rustasa-data` 持久化共享记录（shares.json）与容器 WebUI 地址（webui.json），重建容器不丢。
- 版本镜像：`ghcr.io/molodye/rustasa:<版本>`（如 `v0.7`），`docker inspect` 元数据含版本号；回滚时把 tag 换成旧版本号即可。

## 项目结构

```
src/
  main.rs           # 启动, 0.0.0.0:8084
  state.rs          # CasaOS 兼容响应 Result{success,message,data}
  api/
    router.rs       # 路由 + AppState(共享列表 / WebUI 地址表)
    file.rs         # 文件浏览/编辑/上传/下载(含文件夹 zip)/复制/移动/删除/新建
    share.rs        # SMB + WebDAV 共享管理
    webui.rs        # 容器 WebUI 地址映射(持久化 webui.json)
    ssh.rs          # SSH 终端(系统 ssh + pty + WebSocket)
    monitor.rs      # CPU/RAM/温度/磁盘采集 + 进程级占用聚合
    docker.rs       # Docker 容器面板 (docker CLI)
  service/
    shares.rs       # smb.conf / dav.conf 配置生成与重载
ui/index.html       # 轻量单页 WebUI（磁贴文件视图 / 硬盘卡片 / 监控面板）
Dockerfile          # 多阶段构建（ARG VERSION 注入镜像版本元数据）
.github/workflows/  # CI
```


## 致谢 / 参考

Rustasa 是独立开发的轻量化工具，使用 Rust 从零实现，**未复制 CasaOS 的任何源代码**。

以下交互方式与实现思路参考并致敬了 [CasaOS](https://github.com/IceWhaleTech/CasaOS)：

- 文件浏览交互、根目录可读写的逻辑
- 共享文件夹“共享”角标的交互方式
- SMB 共享（生成 smb.casa.conf 并重载 smbd）的配置方案
- SSH 终端（WebSocket + 伪终端）的交互
- CPU / 内存监控的展示方式
- `{ success, message, data }` 响应格式约定

CasaOS 使用 Apache-2.0。Rustasa 亦采用 Apache-2.0，本工具为独立的轻量化精简版，并非 CasaOS 官方项目。


## 项目分工与致谢

本项目由"需求提出方"与两个 AI 协作完成：

- **molodye（需求提出 / 产品方向）**：提出"轻量化 CasaOS 精简版"构想；确定技术路线（Rust 优先、轻量高效）；明确功能范围（文件管理 / SMB+WebDAV 共享 / SSH 终端 / CPU+存储+网速监控 / Docker 容器与镜像面板）；确定全盘可读写等关键设计决策；完成 GitHub Actions 镜像构建与 NanoPi T4 实机测试。
- **DeepSeek（初版代码实现）**：编写项目初版全部代码——Rust 后端（文件 / 共享 / SSH / 监控 / Docker 模块）、轻量单页 WebUI、Dockerfile 与 GitHub Actions CI；并根据审查意见完成多轮迭代修复（SSH 终端重构、共享持久化、镜像面板等）。
- **opencode（GLM 驱动，代码审查 / 质量把关）**：逐行审查全部代码，并对照官方文档核查第三方 API 的真实性；定位出 axum 路由语法、tokio Stream、WebSocket Clone 等编译错误，以及 Samba 配置未生效、WebDAV 端口冲突、磁盘容量统计、网速字段偏移等功能缺陷；给出修复方案并修订部署命令与文档。

全部代码由 AI 编写：**DeepSeek** 完成初版与迭代实现，**opencode** 负责审查把关与修正；**molodye** 负责需求定义、决策与验证。

感谢 [CasaOS](https://github.com/IceWhaleTech/CasaOS) 的设计思路（见上文"致谢 / 参考"）。
