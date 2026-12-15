## ADDED Requirements

### Requirement: CA certificates for object storage
The runtime image SHALL contain the system's CA certificates, so that the CLI in it can verify
HTTPS object storage without extra files.

#### Scenario: HTTPS client for object storage
- **WHEN** the CLI in the image is pointed at an `https://` object storage endpoint
- **THEN** it builds its HTTPS client from the system's CA certificates and fails only at connecting, and `/etc/ssl/certs/ca-certificates.crt` is present
