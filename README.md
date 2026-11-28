Rustasa 使用说明
================================================================================
项目名称：Rustasa
轻量化的 CasaOS 精简版 —— 用 Rust 单二进制重新实现的 NAS 管理界面。

一、项目定位
--------------------------------------------------------------------------------
Rustasa 只保留 CasaOS 里最常用的几项功能，去掉了应用商店、在线安装/管理镜像等
重组件。后端为单个 Rust 静态二进制，前端为单个轻量 HTML 页面，无 node/前端构建
依赖，资源占用极低，启动接近瞬时。目标平台是 ARM64（如 NanoPi T4）与 x86_64。

二、特性
--------------------------------------------------------------------------------
1. 浏览所有文件
   - 文件浏览器以 /host 为根，可读宿主全盘所有文件。
   - 支持：进入/返回目录、文本在线查看、新建文件夹、上传、下载、
     复制、移动、删除、重命名。
   - 写操作（复制/粘贴/编辑/删除/上传/新建）限定在 /DATA 下，与 CasaOS 一致。

2. 文件共享（SMB + WebDAV）
   - 在 WebUI 中勾选某个文件夹，即产生“共享”角标。
   - 同时生成两套配置：
       * Samba (SMB/CIFS)：/etc/samba/smb.casa.conf，由 smbd 提供，供 Windows /
         macOS / Linux 等在局域网直接访问。
       * WebDAV：由 apache2 mod_dav 提供，路径 /dav/<共享名>，可用 WebDAV 客户端
         或支持 WebDAV 的网盘工具访问。
   - 共享记录持久化到 /var/lib/rustasa/shares.json，容器重启不丢失。

3. SSH 终端
   - 在浏览器里通过 WebSocket 连接宿主机 127.0.0.1:22（或指定端口）。
   - 基于系统 ssh + 伪终端(pty) 双向转发，支持交互式 shell、窗口大小自适应。
   - 密码通过环境变量传递，不会出现在进程列表。

4. CPU / 内存监控
   - 侧边栏每 5 秒刷新一次 CPU 使用率与内存占用。

5. Docker 容器面板
   - 列出宿主机所有容器（带图标）。
   - 对每个容器可执行：启动 / 停止 / 重启。
   - 点击容器查看其配置（由 docker inspect 推导的等效 docker run 命令）。

6. Docker 镜像列表
   - 列出本机所有已下载的 Docker 镜像。
   - 标注每个镜像是“使用中(used)”还是“未使用(unused)”。

三、与 CasaOS 保持一致的部分
--------------------------------------------------------------------------------
- 文件浏览交互、根目录可读、写操作限定 /DATA 的逻辑与 CasaOS 一致。
- 共享文件夹出现“共享”角标的交互方式与 CasaOS 一致。
- SMB 共享由生成 smb.casa.conf 并重载 smbd 实现，机制与 CasaOS 相同。
- SSH 终端为 WebSocket + 伪终端，体验与 CasaOS 一致。
- CPU / 内存监控的展示与 CasaOS 一致。

四、与 CasaOS 不一样的部分
--------------------------------------------------------------------------------
1. 技术栈：CasaOS 后端为多语言/多 Go 服务；Rustasa 为单一 Rust 静态二进制，
   启动更快、内存占用更低、进程更少。
2. 精简范围：不含应用商店、不含在线安装/更新/管理镜像、不含系统设置项、
   不含远程(ZeroTier)等 CasaOS 的扩展组件。
3. 共享协议：CasaOS 只提供 SMB；Rustasa 额外提供 WebDAV。
4. Docker 面板：CasaOS 有完整的应用管理；Rustasa 仅提供“查看容器/镜像 +
   start/stop/restart”的轻量面板，不支持在线创建/编辑容器。
5. 前端：CasaOS 使用 Vue3 重前端；Rustasa 为单个轻量 HTML 页面。

五、适用范围与目标用户
--------------------------------------------------------------------------------
- 适用于：需要在局域网里方便地管理文件、共享文件、远程进终端、
  瞥一眼 CPU/内存、以及管理现有 Docker 容器的 ARM64 / x86_64 小主机或 NAS。
- 典型用户：
   * 拥有 NanoPi / 树莓派 / 其他 ARM 开发板，希望一个轻量 Web 界面管理文件与共享。
   * 已用 docker-compose 等工具管理容器，只需要一个“只看不动配置”的
     lite 版 Portainer 来启动/停止/重启容器、查看配置。
   * 追求低资源占用、快速响应的用户，不愿意跑完整 CasaOS 那套多服务。
- 不适合：
   * 需要应用商店、一键安装大量第三方应用的用户。
   * 需要在线创建/编辑容器配置的深度 Docker 用户。

六、Docker 部署参数
--------------------------------------------------------------------------------
运行方式：宿主网络模式（--network host）+ privileged，以便：
  - 访问宿主机完整文件系统（读）
  - 让容器内的 smbd / apache2 直接占用宿主端口（445 / 8081）
  - SSH 终端通过 127.0.0.1 连到宿主的 sshd
  - 通过 /var/run/docker.sock 管理宿主容器

镜像地址（构建成功后）：
  ghcr.io/molodye/rustasa:latest

docker run 命令：
  docker run -d \
    --name rustasa \
    --privileged \
    --network host \
    -v /:/host:ro \
    -v /DATA:/DATA \
    -v /var/run/docker.sock:/var/run/docker.sock \
    -v rustasa-data:/var/lib/rustasa \
    ghcr.io/molodye/rustasa:latest

参数说明：
  --privileged          需要 root 权限管理 smbd / apache2 / docker 及访问宿主文件。
  --network host        共享宿主网络：SSH 走 127.0.0.1，SMB/WebDAV 直接暴露端口。
  -v /:/host:ro         把宿主机根目录挂载到容器 /host（只读，供文件浏览器读全盘）。
  -v /DATA:/DATA        可写卷，文件浏览器的写操作只允许发生在 /DATA。
  -v /var/run/docker.sock:/var/run/docker.sock
                        让容器内的 docker CLI 能管理宿主机容器/镜像。
  -v rustasa-data:/var/lib/rustasa
                        持久化共享记录（shares.json），容器重建后共享不丢。

端口：
  WebUI / API       8084
  SMB (NetBIOS)     445 (137/138/139 udp)
  WebDAV            8081

前提：
  - 宿主机需已运行 sshd（默认端口 22），SSH 终端才能连接。
  - /DATA 为可写数据目录（可先在宿主机 mkdir /DATA）。

七、构建（可选）
--------------------------------------------------------------------------------
仓库内置 .github/workflows/docker-build.yml，push 到 main 分支会自动用
GitHub Actions 构建 linux/arm64 与 linux/amd64 双架构镜像（当前阶段仅验证构建，
未配置推送）。也可在本机使用仓库内 Dockerfile 手动构建：
  docker build -t rustasa:latest .

八、文件/目录结构
--------------------------------------------------------------------------------
src/
  main.rs          启动入口，监听 0.0.0.0:8084
  state.rs         CasaOS 兼容响应 { success, message, data }
  api/
    router.rs      路由 + 应用状态(共享列表)
    file.rs        文件浏览/编辑/上传/下载/复制/移动/删除/新建
    share.rs       SMB + WebDAV 共享管理
    ssh.rs         SSH 终端(系统 ssh + pty + WebSocket)
    monitor.rs     CPU / 内存采集
    docker.rs      Docker 容器与镜像面板(docker CLI)
  service/
    shares.rs      smb.casa.conf / dav.conf 配置生成与重载
ui/index.html      轻量单页 WebUI
Dockerfile         多阶段构建
.github/workflows/ GitHub Actions CI

================================================================================

九、致谢与参考
--------------------------------------------------------------------------------
Rustasa 是独立开发的轻量化工具，使用 Rust 从零实现，未复制 CasaOS 的任何源代码。

但以下交互方式与实现思路参考并致敬了 CasaOS（IceWhaleTech/CasaOS）：
  https://github.com/IceWhaleTech/CasaOS

  - 文件浏览的交互、根目录可读 / 写操作限定数据目录的逻辑
  - 共享文件夹出现“共享”角标的交互方式
  - SMB 共享通过生成 smb.casa.conf 并重载 smbd 的配置方案
  - SSH 终端(WebSocket + 伪终端)的交互
  - CPU / 内存监控的展示方式
  - { success, message, data } 的响应格式约定

CasaOS 使用 Apache-2.0 许可证。Rustasa 亦采用 Apache-2.0，本工具为独立的
轻量化精简版，并非 CasaOS 的官方项目，也不隶属于 IceWhale。
================================================================================
