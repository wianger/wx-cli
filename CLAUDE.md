# wx-cli Project Rules

## After Every Code Change

**Rust 代码改动后，必须立刻运行：**

```bash
cargo check
cargo test
cargo clippy --all-targets -- -D warnings
```

不允许在这三条都通过之前提交或推送（CI 也会跑 clippy，有警告就失败）。改了命令、参数、输出或提示，要同步更新 README.md 和 SKILL.md。

wx 只支持 Windows（`src/main.rs` 里非 Windows 编译直接报错），`cargo check` / `cargo test` 都要在 Windows 上运行。

## Cargo.toml 修改规则

- 修改版本号后，必须运行 `cargo update --workspace` 更新 Cargo.lock
- 改完后运行 `cargo check` 验证

## Git 规则

- 每次 commit 后必须 push（`git push origin main`）
- 发布：改 Cargo.toml 的版本号并推送到 main，release.yml 发现这个版本还没有标签就自动测试、编译、打标签并发布；推送前确认 `cargo check` 和 `cargo update --workspace` 都已完成
- remote 使用 `origin` → `https://github.com/wianger/wx-cli.git`
- 不要使用已 DMCA 的 `jackwener/wx-cli`

## CI 结构

```
test job（Windows；每次推送到 main 由 release.yml 调用 ci.yml，只跑一遍）
        ↓ 通过后
build job（Windows，编译并测试安装器；版本号变了、打 tag 或手动运行时才编译）
        ↓ 通过后
release job（版本号变了或打 tag 时发布 wx-setup.exe 和 wx-setup.exe.sha256；打 tag 时 tag 必须和 Cargo.toml 版本一致）
```
