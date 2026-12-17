# WebSocket Link Test Certificates

Test-only self-signed ECDSA P-256 loopback certificates (`localhost` and `127.0.0.1`) used exclusively by `crates/dim-app-server/tests/rutis_links_flow.rs`. Not used in production.

Files:
- `ca.pem`: test CA certificate (CA private key is not stored).
- `server.pem` / `server-key.pem`: server certificate signed by `ca.pem` with SAN `DNS:localhost, IP:127.0.0.1`.
- `client.pem` / `client-key.pem`: admitted mTLS client certificate signed by `ca.pem`.
- `other-client.pem` / `other-client-key.pem`: second client certificate signed by `ca.pem` for fingerprint-rejection tests.
