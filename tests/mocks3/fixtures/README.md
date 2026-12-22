# mocks3 fidelity fixtures

These fixtures pin the mock S3 error response shape (MS-06). Real RustFS 1.1.0 response
samples are collected during P0 (T0.4/T0.5) and should replace these files if the status
line, header set or XML body differs. Tests in crates/kvs3-mocks3 compare mock responses
against these files.
