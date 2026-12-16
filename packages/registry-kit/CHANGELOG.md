# Changelog

## 0.7.2

- Update the HTTPS client to ureq 3.6, and update locked dependencies including Rustls 0.23.49.
- Reorganize the documentation as a manual for library users, with a fuller quick start.

## 0.7.1

- Update the HTTPS client to ureq 3.5.2 and preserve per-read and per-write timeouts when applying the overall request deadline.
- Update locked dependencies, including Rustls, and keep the optional `test-support` HTTPS fixture compatible with Rustls 0.23.48.

## 0.7.0

- First crates.io release of Registry Kit, a Rust library for authenticating
  signed pack catalogs, acquiring artifacts and resolving dependencies.
- Cache verified artifacts by digest and validate lockfiles that record the
  resolved pack versions.
