# Rustasa

轻量化的 CasaOS 精简版，Rust 单二进制实现。只保留三个核心功能 + 监控 + Docker 容器面板，不含应用商店 / 在线安装镜像。

## 功能

- **浏览所有文件**：根 `/` 全盘可读写；可对任何文件复制/粘贴/删除/编辑/上传/新建。
- **SMB 共享**：勾选文件夹 → 生成 `/etc/samba/smb.casa.conf` → smbd 提供局域网共享，文件右下角显示"共享"角标。
- **WebDAV 共享**：同一共享通过 apache2 `mod_dav` 提供 `/dav/<name>` 访问。
- **SSH 终端**：WebSocket + 系统 ssh 通过 pty 双向转发，连接本机 `127.0.0.1:port`。
- **CPU/RAM 监控**：每 5s 刷新。
- **Docker 容器面板**：挂载 docker.sock，列出容器（图标），可 start/stop/restart，支持一键升级（按需唤醒 Watchtower 单次运行，完成即自动退出，无常驻后台；CLI 与 compose 部署的容器均适用）；点击查看 `inspect` 推导的等效 `docker run` 配置；并可查看本机 Docker 镜像（标注 used/unused）。

## 端口

| 服务 | 端口 |
|---|---|
| WebUI / API | 8084 |
| SMB | 445 |
| NetBIOS | 137/138/139 |
| WebDAV | 8081 |

## 构建

GitHub Actions（`.github/workflows/docker-build.yml`）在 `main` 分支 push 时自动构建 `linux/arm64,linux/amd64` 双架构镜像并推送到 GHCR：

```
ghcr.io/molodye/rustasa:latest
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
  ghcr.io/molodye/rustasa:latest
```

> 需以 root / `--privileged` 运行，以便管理 smbd、apache2 和访问宿主文件。
> 宿主机需已运行 sshd（端口如 22）供 SSH 终端连接。

- **挂载 `/` 到 `/host` 为读写**：文件浏览器可读写全盘，包括系统目录和所有已挂载的硬盘/固态硬盘；新挂载的盘会自动出现，无需修改任何配置。
- apache2（WebDAV）**只监听 8081**，不占宿主机 80 端口。

## 项目结构

```
src/
  main.rs           # 启动, 0.0.0.0:8084
  state.rs          # CasaOS 兼容响应 Result{success,message,data}
  api/
    router.rs       # 路由 + AppState(共享列表)
    file.rs         # 文件浏览/编辑/上传/下载/复制/移动/删除/新建
    share.rs        # SMB + WebDAV 共享管理
    ssh.rs          # SSH 终端(系统 ssh + pty + WebSocket)
    monitor.rs      # CPU/RAM 采集
    docker.rs       # Docker 容器面板 (docker CLI)
  service/
    shares.rs       # smb.conf / dav.conf 配置生成与重载
ui/index.html       # 轻量单页 WebUI
Dockerfile          # 多阶段构建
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
