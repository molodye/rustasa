# Rustasa

轻量化的 CasaOS 精简版，Rust 单二进制实现。只保留三个核心功能 + 监控 + Docker 容器面板，不含应用商店 / 在线安装镜像。

## 功能

- **浏览所有文件**：根 `/` 全盘可读；写操作（复制/粘贴/删除/编辑/上传/新建）限定在 `/DATA`。与 CasaOS 一致。
- **SMB 共享**：勾选文件夹 → 生成 `/etc/samba/smb.casa.conf` → smbd 提供局域网共享，文件右下角显示"共享"角标。
- **WebDAV 共享**：同一共享通过 apache2 `mod_dav` 提供 `/dav/<name>` 访问。
- **SSH 终端**：WebSocket + 系统 ssh 通过 pty 双向转发，连接本机 `127.0.0.1:port`。
- **CPU/RAM 监控**：每 5s 刷新。
- **Docker 容器面板**：挂载 docker.sock，列出容器（图标），可 start/stop/restart，点击查看 `inspect` 推导的等效 `docker run` 配置；并可查看本机 Docker 镜像（标注 used/unused）。

## 端口

| 服务 | 端口 |
|---|---|
| WebUI / API | 8084 |
| SMB | 445 |
| NetBIOS | 137/138/139 |
| WebDAV | 8081 |

## 构建

GitHub Actions（`.github/workflows/docker-build.yml`）在 `main` 分支 push 时自动构建 `linux/arm64,linux/amd64` 镜像，当前仅验证构建成功，未配置推送。

## 运行（NanoPi T4）

```bash
docker run -d \
  --name rustasa \
  --privileged \
  --network host \
  -v /:/host:ro \
  -v /DATA:/DATA \
  -v /var/run/docker.sock:/var/run/docker.sock \
  -v rustasa-data:/var/lib/rustasa \
  rustasa:latest
```

> 需以 root / `--privileged` 运行，以便管理 smbd、apache2 和访问宿主文件。
- **挂载 `/` 到 `/host` 为只读**：文件浏览器可读全盘，但**写操作（复制/粘贴/编辑/删除/上传/新建）限定在 `/DATA`**（与 CasaOS 一致）。共享 `/DATA` 下的目录可正常读写；共享 `/host` 下的目录只读。
- apache2（WebDAV）**只监听 8081**，不占宿主机 0 端口。

> 宿主机需已运行 sshd（端口如 22）供 SSH 终端连接。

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

- 文件浏览交互、根目录可读 / 写操作限定数据目录的逻辑
- 共享文件夹“共享”角标的交互方式
- SMB 共享（生成 smb.casa.conf 并重载 smbd）的配置方案
- SSH 终端（WebSocket + 伪终端）的交互
- CPU / 内存监控的展示方式
- `{ success, message, data }` 响应格式约定

CasaOS 使用 Apache-2.0。Rustasa 亦采用 Apache-2.0，本工具为独立的轻量化精简版，并非 CasaOS 官方项目。
