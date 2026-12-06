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
   - 磁贴网格视图（类 Windows 文件夹），右上角常驻：上传 / 新建。
   - 支持：进入/返回目录、新建文件夹、上传、下载（文件夹自动打包 zip）、
     复制、剪切、粘贴、移动、删除、重命名；每项右上角 ⋮ 菜单。
   - 写操作（复制/粘贴/编辑/删除/上传/新建）可在全盘进行（宿主机根目录以可写方式挂载到 /host）。

2. 存储卡片
   - 文件页下方按物理挂载点逐盘展示，挂载几个显示几个。
   - 明确区分"系统盘 / 数据盘"（徽标标识）。
   - 进度条显示已用占比，并显示已用/剩余/总容量（GB）与各自百分比。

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
   - CPU / RAM 各一张卡片，渐变进度条实时显示占用，3 秒自动刷新。
   - CPU 卡显示温度（自动探测 hwmon / thermal zone）；RAM 卡显示总容量。
   - 点击卡片下拉展开 Top10 进程占用（CPU 模式按百分比、RAM 模式按 MB），
     后端直接读取 /proc 聚合（不依赖 htop），仅在展开时拉取，最省资源。

5. Docker 容器面板
   - 列出宿主机所有容器（带图标）。
   - 对每个容器可执行：启动 / 停止 / 重启 / 一键升级。
   - 一键升级：按需唤醒 Watchtower（docker run --rm ... --run-once），只升级指定
     容器，完成后立即退出并自动清理自身，无常驻后台、不占资源。CLI 部署与
     compose 部署的容器均适用（按原配置重建，compose 管理标签保留）。注意：
     升级期间该容器服务短暂中断；挂载了卷/目录的数据不受影响，未挂载的
     容器内数据会丢失（升级前有确认弹窗提示）。
   - 点击容器查看其配置：类 Excel 表格（网络模式 / IP / 端口映射（外部→内部+协议）/
     文件夹映射 / 重启策略 / 创建时间等），并提示可用 -p 新端口:内部端口 自定义
     外部端口（内部端口固定，外部端口可自定义以避开占用）。

6. 容器 WebUI 导航
   - 点击容器名或"打开"按钮：已配置地址则智能跳转——先探测内网地址(1.5s)，
     通则走内网，不通自动回落域名；未配置则弹出地址编辑窗。
   - 弹窗可分别配置"内网地址"与"域名地址"（都可留空；双空保存=清除配置）。
   - 名字旁显示 WebUI 徽标标识已配置容器；没有 WebUI 的容器不配置即可。
   - 配置持久化到 /var/lib/rustasa/webui.json，容器重启不丢。

7. Docker 镜像列表
   - 列出本机所有已下载的 Docker 镜像。
   - 标注每个镜像是“使用中(used)”还是“未使用(unused)”。

三、与 CasaOS 保持一致的部分
--------------------------------------------------------------------------------
- 文件浏览交互、根目录可读写的逻辑。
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
   start/stop/restart/一键升级”的轻量面板，不支持在线创建/编辑容器。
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
  - 访问宿主机完整文件系统（读写）
  - 让容器内的 smbd / apache2 直接占用宿主端口（445 / 8081）
  - SSH 终端通过 127.0.0.1 连到宿主的 sshd
  - 通过 /var/run/docker.sock 管理宿主容器

镜像地址（CI 自动推送；首次推送后需在 GitHub Packages 设置中改为 Public）：
  ghcr.io/molodye/rustasa:latest

docker run 命令：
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

端口映射说明：
  内部端口固定（WebUI 8084 / WebDAV 8081 / SMB 445），外部端口可自定义——
  例如宿主 8084 被占用时改成 -p 50001:8084，之后访问 http://IP:50001 即可。
  SMB 端口(445)一般不建议修改（Windows/macOS 客户端默认连 445）。

参数说明：
  --privileged          需要 root 权限管理 smbd / apache2 / docker 及访问宿主文件。
  --network host        共享宿主网络：SSH 走 127.0.0.1，SMB/WebDAV 直接暴露端口。
  -v /:/host            把宿主机根目录挂载到容器 /host（读写，供文件浏览器浏览/编辑全盘，
                        含系统目录与所有已挂载的硬盘；新挂载的盘自动可见，无需单独处理）。
  -v /var/run/docker.sock:/var/run/docker.sock
                        让容器内的 docker CLI 能管理宿主机容器/镜像。
  -v rustasa-data:/var/lib/rustasa
                        持久化共享记录（shares.json）与容器 WebUI 地址（webui.json），
                        容器重建后不丢。

版本镜像：
  ghcr.io/molodye/rustasa:<版本>（如 v0.7）。docker inspect 元数据含版本号
  （org.opencontainers.image.version）。回滚 = 运行命令中把 tag 换成旧版本号。

端口：
  WebUI / API       8084
  SMB (NetBIOS)     445 (137/138/139 udp)
  WebDAV            8081

前提：
  - 宿主机需已运行 sshd（默认端口 22），SSH 终端才能连接。
  - 首次拉取镜像前，需将 GitHub Packages 中的 rustasa 包设为 Public（一次性）。

七、构建（可选）
--------------------------------------------------------------------------------
仓库内置 .github/workflows/docker-build.yml，push 到 main 分支会自动用
GitHub Actions 构建 linux/arm64 与 linux/amd64 双架构镜像，并推送到
ghcr.io/molodye/rustasa:latest（首次推送后需在 GitHub Packages 设置中改为
Public）。打 v* 标签（如 v0.7）会额外产出对应版本镜像。
也可在本机使用仓库内 Dockerfile 手动构建：
  docker build -t rustasa:latest .

八、文件/目录结构
--------------------------------------------------------------------------------
src/
  main.rs          启动入口，监听 0.0.0.0:8084
  state.rs         CasaOS 兼容响应 { success, message, data }
  api/
    router.rs      路由 + 应用状态(共享列表 / WebUI 地址表)
    file.rs        文件浏览/编辑/上传/下载(含文件夹 zip)/复制/移动/删除/新建
    share.rs       SMB + WebDAV 共享管理
    webui.rs       容器 WebUI 地址映射(持久化 webui.json)
    ssh.rs         SSH 终端(系统 ssh + pty + WebSocket)
    monitor.rs     CPU/RAM/温度/磁盘采集 + 进程级占用聚合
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

  - 文件浏览的交互、根目录可读写的逻辑
  - 共享文件夹出现“共享”角标的交互方式
  - SMB 共享通过生成 smb.casa.conf 并重载 smbd 的配置方案
  - SSH 终端(WebSocket + 伪终端)的交互
  - CPU / 内存监控的展示方式
  - { success, message, data } 的响应格式约定

CasaOS 使用 Apache-2.0 许可证。Rustasa 亦采用 Apache-2.0，本工具为独立的
轻量化精简版，并非 CasaOS 的官方项目，也不隶属于 IceWhale。
================================================================================

十、项目分工与致谢
--------------------------------------------------------------------------------
本项目由"需求提出方"与两个 AI 协作完成：

- 需求提出 / 产品方向（molodye）：
  * 提出"轻量化 CasaOS 精简版"的构想
  * 确定技术路线（Rust 优先、轻量高效）
  * 明确功能范围（文件管理 / SMB+WebDAV 共享 / SSH 终端 / CPU+存储+网速监控 /
    Docker 容器与镜像面板）
  * 确定全盘可读写等关键设计决策
  * 完成 GitHub Actions 镜像构建与 NanoPi T4 实机测试

- 初版代码实现（DeepSeek）：
  * 编写项目初版全部代码：Rust 后端（文件 / 共享 / SSH / 监控 / Docker 模块）
  * 轻量单页 WebUI、Dockerfile 与 GitHub Actions CI
  * 并根据审查意见完成多轮迭代修复（SSH 终端重构、共享持久化、镜像面板等）

- 代码审查 / 质量把关（opencode，GLM 驱动）：
  * 逐行审查全部代码，对照官方文档核查第三方 API 真实性
  * 定位 axum 路由语法、tokio Stream、WebSocket Clone 等编译错误
  * 定位 Samba 配置未生效、WebDAV 端口冲突、磁盘容量统计、网速字段偏移等
    功能缺陷
  * 给出修复方案，修订部署命令与文档

全部代码由 AI 编写：DeepSeek 完成初版与迭代实现，opencode 负责审查把关与修正；
molodye 负责需求定义、决策与验证。

感谢 CasaOS（IceWhaleTech）的设计思路（见"九、致谢与参考"）。
================================================================================
