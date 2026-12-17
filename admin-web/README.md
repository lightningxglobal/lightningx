# LightningX admin-web

从 Go 仓库 d8fd859f7 的 admin-web 迁入 Vue 页面与组件。功能及权限边界见 [docs/admin_design.md](../docs/admin_design.md)。

使用 npm ci 安装依赖，npm run dev 在本机 5175 端口启动。ADMIN_API 指向 Rust admin，PUB_API 指向 pub-gateway。两个值只填服务地址。浏览器使用同源 /api/pri/v1/admin/ 和 /api/pub/v1/。禁止把内部管理令牌写入前端环境。

services/admin/contracts 中的权限、功能和接口描述用于生成页面类型。admin-openapi.json 保留迁移清单，不能据此判断服务已接入。开发和发布构建均访问真实服务。

- npm run check 检查类型、样式、生成结果、组件和覆盖率。
- npm run build 构建并检查发布产物没有测试数据。
- npm run e2e 单独构建 dist-e2e，使用浏览器测试夹具验证交互。不要部署这个目录。此项不能代替 Rust 服务联测。
