# Auth TLS fixture

This test CA, localhost server certificate and private key are synthetic fixtures
shared with the repository's Registry Kit TLS tests. They protect no real data.
Only the auth transport's in-process test client trusts this CA; tests do not
modify the host trust store or disable certificate verification.
