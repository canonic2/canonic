# Changelog

## 0.11.0

- **Breaking:** Every HTTPS registry must support TLS 1.3 with X25519MLKEM768. `Fetcher::allow_classical_tls` and `Fetcher::require_hybrid_tls` are removed; delete calls to `require_hybrid_tls`, and upgrade any registry that relied on `allow_classical_tls` before you update.
- **Breaking:** Versioned trust accepts only schema 2 roots and `registry-signatures` documents. Each role needs a threshold of at least two and valid signatures from both Ed25519 and ML-DSA-65 keys. Schema 1 roots are refused, including those in saved checkpoints.
- To migrate versioned trust, publish a dual-signed schema 2 root, verify its key fingerprints independently and review it before replacing older state. Keep your existing revocation records.
- Use `testing::versioned` to create dual-signed roots and signature documents in your tests.

## 0.10.0

- HTTPS downloads now require TLS 1.3 with X25519MLKEM768. A registry that only supports conventional key exchange will fail to connect by default.
- Use a separate `Fetcher::new(timeout).allow_classical_tls()` for a registry that needs conventional key exchange. Certificate and hostname checks still apply. Call `require_hybrid_tls()` to restore the default.

## 0.9.0

- Use `dual_signed_catalog` with an independently verified ML-DSA-65 public key to require both Ed25519 and ML-DSA-65 signatures over the same catalog bytes.
- Version 2 trust roots require signatures from both key types for each role and reject a return to version 1. Existing version 1 roots remain supported.
- Use `require_hybrid_tls` to restrict HTTPS acquisition to TLS 1.3 with X25519MLKEM768 for registries that support it.

## 0.8.1

- HTTPS acquisition uses the AWS-LC cryptography provider and prefers hybrid post-quantum key exchange (X25519MLKEM768). Hosts that support only conventional key exchange still work, and a process-wide rustls provider installed by your application doesn't affect these connections.
- The `test-support` HTTPS server accepts only TLS 1.3 clients that offer X25519MLKEM768. `Server::fetcher` does; any other client you point at the server must support it too.

## 0.8.0

- **Breaking:** `AcquisitionError::Response` now has `status` and `encoding` fields, and its message names the HTTP status and any `Content-Encoding` the host sent. Match it as `AcquisitionError::Response { .. }`.
- Update the locked `cc` build dependency to 1.15.0.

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
