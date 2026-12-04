# 管理网页公网 HTTPS 入口

管理网页：`https://47.90.163.122:8443/testflying/`。根路径跳转到该地址；`/testflying/` 前缀映射到中心内部 `/connector-setup/`。旧网页入口已下线：8443 的 `/connector-setup`、`/connector-setup/` 及其管理API/资源均返回404；80/443 的 `/store-api/connector-setup` 和子路径同样返回404。已经打开旧页面的浏览器需要切换到新地址。标签页图标使用 Testflying 品牌 SVG。其他路径（包括 `/v1/`、`/store-api/`）返回 404。

误用 `http://47.90.163.122:8443/` 时，以308自动跳转到同IP、同8443端口的HTTPS，保留路径、百分号编码和查询参数，不再显示“plain HTTP request was sent to HTTPS port”的400。跳转主机固定，不采用客户端Host。通过受管 `scripts/migrate_web_gateway.py --https-redirect` 部署，只更新8443网页块；80/443现有业务协议不改变。采用 [NGINX 497 错误处理](https://nginx.org/en/docs/http/ngx_http_ssl_module.html#errors)，正常HTTPS响应不受影响。

现有 Nginx 容器继续管理端口80、443，并新增8443；不启动第二个公共代理、不迁移禅道。由于容器只挂载一个配置文件，`server.conf` 独立维护后由迁移脚本渲染追加到原配置，避免重建容器增加挂载。完整旧配置保留，原 `/store-api/` 转发、1GiB上传限制、WSS、HTTP行为和私有证书均不改。

## 证书与续期

同一IP已有的公网证书由 `infominer-cert-renew.timer` 每日两次检查续期，来源 `/etc/infominer-acme/live/infominer-ip`。该来源仅被读取，不改变 InfoMiner 的配置或续期任务，也不新建重复的 ACME 账号或订单。

`testflying-web-certificate.timer` 每15分钟运行专用同步器，校验IP、有效期、权限、密钥配对和来源稳定性，再同步到现有容器证书挂载内的 `testflying-web/` 子目录。只有证书更新或上次加载未完成时才 `nginx -t` 和平滑reload，避免反复reload影响长连接。失败恢复原证书；私有节点证书文件不改。

可用 `systemctl status testflying-web-certificate.timer`、`journalctl -u testflying-web-certificate.service` 查看状态和安全错误类型。该公网入口依赖上述现有续期任务，不能在移除 InfoMiner 时直接删除公共证书来源；届时先迁移证书所有权。

## 兼容与业务数据

`STORE_API_PUBLIC_URL` 仍为原443 `/store-api` 地址。外部 API、节点 WSS、任务、上传、升级下载地址、新安装包配置及节点私有CA均保持原样。新网页使用相对地址请求同源管理接口，无需更改业务接口或节点版本。

管理员会话持久化到独立 `setup_sessions` 表，只存会话ID和管理员凭据的HMAC摘要及到期时间。中心0.1.10起改为连续七天未使用失效：打开后台、回到可见页面或真实交互时续期，浏览器Cookie同步刷新；限频每分钟一次，没有自动续期计时器，查询和后台轮询不续期。重启后保留，退出、过期或管理员Token改变后失效。现有未过期会话可直接续期，过期会话不复活。原业务表不删除或重建。新地址的Cookie路径与旧地址不同，因此第一次访问新地址需要解锁一次；之后有效期内重新部署无需重复解锁。

## 部署、验证与回滚

通过受管入口运行 `scripts/migrate_web_gateway.py`。先保存 `/opt/testflying-store-api/backups/{runId}/nginx.conf` 和脱敏身份/数据摘要。上线核对公网证书、重定向、静态资源、匿名拒绝、登录/刷新/登出、新入口业务路径拒绝以及旧HTTP/HTTPS和禅道。配置失败自动恢复原文件并reload；外部验证失败同样回退并停用新增定时器。

服务器现有业务数据库仅以只读连接做业务记录摘要核对；验证只创建和撤销管理会话，不调用真实商店写接口、不触发截图任务。部署与清理结果追加到 `docs/verification.json`，回滚文件属于正式运维证据，不自动过期。

已上线旧网页入口后，可通过受管入口运行 `scripts/migrate_web_gateway.py --rename-path`。该模式核对已发布Nginx和fragment哈希，只替换网页server块并验证旧地址跳转、新页面、管理接口及旧443/80入口；失败恢复配置及fragment，不停用既有证书定时器。不重启中心、不修改外部API或节点地址。

移除旧入口使用受管 `scripts/migrate_web_gateway.py --retire-legacy`。按上次发布哈希核对配置，在原80/443业务代理旁加入精确管理路径拒绝规则，移除8443的旧地址兼容；原业务代理块、WSS/上传配置及证书保持原字节。失败恢复原Nginx和网页fragment，不删除程序、历史发布或任何业务记录。更新发布元数据的 `webGatewayPublication.legacyManagementRemoved` 和网关基线后，后续中心部署会使用新网页验证管理接口，业务接口继续使用原地址及私有CA。中心和节点程序均不需要重新构建或升级。

## 账号与应用缓存

中心0.1.11起，管理会话验证成功后先恢复本机账号/应用元数据和上次选中的账号，再后台读取中心缓存。数据未变化时复用DOM，切换到已缓存账号即时显示，过时响应不能覆盖新选择。后台失败保留列表，但未更新成功的数据保持只读，仍可切换账号、筛选或重试。这里不请求Apple/Google同步，也不续期管理员会话。

缓存通过管理节点列表返回的HMAC作用域与中心及管理员凭据隔离；外部节点接口不增加此字段。仅保存白名单展示字段，不保存Token、私钥、安装凭据、原始错误或未提交表单。记录七天过期，最多2MiB，过大时优先保留账号选择；存储禁用、损坏或空间不足时回退网络读取。退出/会话失效清除本机记录，刷新仅清空内存，已有业务数据库不变。

## 更早的后台服务下线

早期系统是 Docker Compose 项目 `testflying-server`：FastAPI 0.1.0 的 `api`（8000/admin）、旧 `connector`（8100）、专属 `postgres`、`minio`（9000/8082）和已退出的 `minio-init`。它与当前127.0.0.1:8200的Rust中心无关，也不同于上文管理网页地址的兼容入口。

受管下线使用 `deploy/decommission-early-backend.py`，先锁定完整容器ID、镜像、角色、端口和3处存储身份，检查独占网络/外部引用/启动来源及容量。停止旧服务后，把容器根文件系统、冷态数据卷、绑定目录、完整Docker配置和Compose文件归档到 `/opt/testflying-store-api/backups/{runId}/legacy-backend/`；目录0700、含凭据的配置0600，不输出凭据。全部归档和现用中心连续性检查完成后才逐个移除旧容器。

不删除数据卷、镜像、网络、源部署目录或本地server源码；不使用全局prune或 `down -v`。归档和原卷长期保留供回滚，完整配置位于私有文件 `containers.private.json`，不应贴入聊天或公开仓库。删除前失败会恢复仍存在容器的原重启策略/运行状态，逐步结果持久写入私有目录的manifest。正式结果汇总到 `docs/verification.json`，现用中心/节点版本和入口保持不变。

2026-12-04已执行下线：上述5个旧容器均已移除，8000/8100/9000/8082无监听；原3处存储目录及全部镜像/网络保留。正式归档位于 `/opt/testflying-store-api/backups/e8fae98d4576425b8fd00a87a153a682/legacy-backend/`，8个归档共1,746,898,944字节，逐文件SHA256见验证报告。当前Rust中心PID、业务记录、配置、证书和其他11个容器均保持，当前组件版本未改变。本次保留了前述旧管理网页入口的移除，没有执行回退。
