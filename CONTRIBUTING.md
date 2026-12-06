# Contributing to Astmora Link

Thank you for your interest in contributing to Astmora Link!

## Getting Started

1. Fork the repository and create a feature branch from `main`.
2. Build the Web Console first (`cd web && pnpm install && pnpm build`) before running Rust builds or tests that embed `web/dist`.
3. Run tests before opening a Pull Request:
   ```bash
   cd web && pnpm build && cd ..
   cargo test --workspace
   ```

## Guidelines

- Keep commits focused and descriptive (Conventional Commits style preferred, e.g. `feat(p2p): ...`, `fix(tun): ...`).
- Never commit secrets, personal server IPs, local databases, signing keys, or prebuilt platform binaries.
- Add or update unit/integration tests for protocol, routing, security policy, and storage changes.

## License

By contributing to Astmora Link, you agree that your contributions will be licensed under the [Apache License, Version 2.0](LICENSE).
