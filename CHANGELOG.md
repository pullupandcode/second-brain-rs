# Changelog

## [Unreleased]

## [0.6.1] - 2026-12-28

### Fixed

- ChatGPT and other MCP clients can now identify read-only tools such as `search` and `read_note` (#59). Both `tools/list` and HTTP `GET /tools` return `readOnlyHint`, `destructiveHint` and `openWorldHint` for every tool. `daily_note_get` remains write-capable because it can create a missing note.

### After upgrading

Restart the server and refresh your client's cached tool list. Existing permissions and configuration are unchanged.

## [0.6.0] - 2026-12-27

### Before you upgrade

- Back up the state directory. Startup adds actor columns to existing audit databases and checks that the audit store is writable. By default, a failed audit start record blocks the mutation with `audit_unavailable`. Set `audit.best_effort = true` only if you accept writes without a durable start record.
- Use HTTPS for trusted JWT issuers. Plain HTTP now requires `auth.allow_insecure_issuers = true`. The server stops at startup if it cannot build the verification client.
- **Breaking Rust API changes** require a minor version bump before 1.0. Handle the `Result` from `build_authenticator` and pass a `&WriteActor` to `Runtime::dispatch` and `VaultWriter` mutations. Update struct literals for `AuditInput.actor`, `VaultWriterOptions.audit_best_effort` and `ParsedMarkdown.unsupported_frontmatter`. Integrations using the MCP SDK must account for the move to rmcp 3.

### Configuration and observability

- Generate validated TOML with `second-brain-rs config`. Choose `--default`, `--lyt` or `--para`, or use `--interactive` to customize settings without overwriting an existing file.
- Export HTTP and MCP tool spans to an OTLP/HTTP collector of your choice. Configure the endpoint, service name, optional deployment environment and authentication header under `[otlp]`. Supply credentials through an environment variable. Export is off by default.
- Follow the new installation, deployment and workflow guides, including OIDC setup for Authentik, Authelia and Keycloak.

### Vault and search

- Scan for external edits every 30 seconds by default and refresh the index when notes change. Set `index.refresh_interval_seconds = 0` to disable scanning.
- Retry rejected FTS5 queries such as `hello-world` as literal terms. Return `invalid_query` if both attempts fail.
- Merge record template frontmatter into one block. Refuse unsafe updates or template merges with `unsupported_frontmatter` to preserve unsupported YAML.

### Security and audit

- Record the authenticated actor in write audit rows and audit framework metadata changes. Create private state directories and SQLite files on Unix with modes `0700` and `0600`, respectively.
- Check the token issuer before fetching verification keys and warn about risky authentication settings at startup.
- Update JSON parsing, TLS verification, trust roots, URL handling, Tokio, bundled SQLite, MCP and QUIC dependencies to address security advisories.

Included changes from #54, #57, #55 and #56.

## [0.5.2] - 2026-09-18

- Build and smoke-test downloadable native executables for Linux x86-64, Windows x86-64, and macOS Apple Silicon/Intel in pull-request CI.
- Automatically publish version-bumped main merges as immutable GitHub releases after all tests and platform builds pass.
- Package the executable, example configuration, README and licenses; upload SHA-256 checksums before publication.
- Validate Cargo/lockfile/changelog versions and release tags, with resumable draft uploads and no rewriting of published releases.
- Document binary installation, release permissions, versioning and recovery procedures.

## [0.5.1] - 2026-09-18

- Keep incomplete audit attempts in the live store by deferring retention; reserve archive destinations without overwriting existing history and commit completion/provenance in one transaction.
- Reject trash paths that normalize to the vault root and Windows drive-prefixed vault paths.
- Preserve Unix permission bits during replacement, frontmatter and marker writes; prepare replacement files with restricted temporary permissions.
- Exercise storage replacement and path validation on Windows CI using Tokio's documented existing-file replacement behavior.
- Reconcile the PR stack after #52 incorporated storage, frameworks and authentication together; preserve all v0.5.0 behavior.

## [0.5.0] - 2026-09-18

Combined delivery through #52, including the storage and framework scopes below.
Versions 0.3.0 and 0.4.0 were planned scope labels, not separately published releases.

- Verify production RS256/ES256 JWT access tokens against configured issuer JWKS;
  enforce issuer, audience, subject, expiry, optional not-before and algorithm/key
  metadata. Development scope tokens are never accepted in JWT mode.
- Cache keys per issuer with serialized rollover, TTL expiry, bounded async HTTP,
  failed-fetch cooldown and fail-closed refresh. Use AWS-LC cryptography.
- Authenticate each dispatched MCP request asynchronously; preserve all eight
  independent scopes and allow the exact configured public Host for HTTPS proxies.
- Restore reference development-mode fallback scopes for missing headers.
- Record authentication outcomes and peer IP without bearer contents; honor
  explicit argument logging with conventional credential redaction.
- Add signed-token adversarial, live HTTP, boundary, redaction, concurrency,
  configuration and mutation-test evidence; document deployment and limitations.
- Pre-1.0 API migration: `Authenticator::authenticate` returns `AuthFuture` and must
  be awaited. `AuthContext` now includes issuer, audience and optional token ID;
  operational log entries optionally include arguments. `exp` is required as
  intentional hardening over the pinned reference's optional-exp behavior.

## [0.4.0] - Included in 0.5.0

- Add reference-compatible framework schemas, LYT/PARA/Zettelkasten presets, overlays, and atomic registry persistence.
- Implement framework initialization, registration, listing, validation/reload, and live composition without restart.
- Create schema-driven records with UTC filename tokens, templates, scheduled fields, and normalized meeting attendee links.
- Add dated captures and source-ID replacements with audited optimistic writes and immediate index refresh.
- Implement daily-note creation, protected-section append, and marker repair through the audited writer.
- Populate vault structure and record-type discovery; find map/index notes using effective schema folders, with English locale ordering matching the pinned reference.
- Normalize ISO date forms and overflow consistently across records, captures, and daily notes, including local timezone and daylight-saving resolution, signed extended years, and JavaScript date bounds.
- Apply effective path policy to schema, registry, template, and note access; provide a copyable LYT schema.

## [0.3.0] - Included in 0.5.0

- Implement atomic create/replace, frontmatter patches and marker replacements with optimistic hashes, cooldown and per-path serialization.
- Serialize numeric frontmatter with JavaScript canonical number spelling, preserving finite values across write/read roundtrips.
- Add soft deletion with collision-safe trash destinations and separate permanent deletion.
- Persist append-only audit lifecycle and successful-write provenance, recover incomplete attempts and rotate oversized audit databases at startup.
- Apply reloadable path policy, quarantine and symlink protections to every mutation; refresh the index after successful runtime writes.
- Add `[deletes].trash_path` and writer APIs for framework, capture and daily-note workflows.
- Resolve filesystem spelling before mutation policy and locking, closing case-alias bypasses on case-insensitive filesystems; serialize index snapshot refreshes.
- Intentional pre-1.0 API change: `Runtime` no longer implements `UnwindSafe`
  because shared async mutation/refresh state requires explicit panic-boundary handling.

## [0.2.0] - 2026-09-16

- Incorporate the phase-2 vault reader, parser, SQLite index, path policy and tests.
- Authenticate every protected MCP request and forward its context; expose
  structured tool results, scope failures, prompts, bounded JSON parsing and
  request/header consistency checks over stateless HTTP.
- Match reference initialization defaults and ignore unused method parameters
  before SDK decoding, preserving header binding and scoped dispatch.
- Complete 31 base/34 optional-OCR tool schemas and eight-scope discovery.
- Load/reload vault skill maps, admin diagnostics and separately scoped prompts;
  share privacy policy across readers/index and future writers, including aliases.
- NFC-normalize hard-deny comparisons before Unicode case-insensitive matching
  across platforms, including missing
  path prefixes and skill reloads, to prevent configured-denylist case and
  canonical-Unicode-alias bypasses.
  Soft ignored globs and ordinary path identity remain case-sensitive.
- Add in-memory OCR notebook/renumber queue and status contract.
- Preserve correctly rounded floating-point JSON tool arguments and correlate
  fractional or large numeric JSON-RPC IDs through the stateless transport;
  normalize input numbers to ECMAScript precision, including integers above 2^53.
- Match ECMAScript canonical numeric scalar formatting, including exponent
  thresholds, signed zero and finite-number checks; share the parser with
  framework schema parsing.
- Fix empty root/search inputs, canonical folder listings, directory errors,
  frontmatter tag order/body-only links, and escaped string/list roundtrips.
- Fail closed for JWT mode until the production verifier release; pending tools
  return errors rather than successful `not_implemented` responses.
- Update vulnerable/yanked dependency versions without advisory exceptions.
- Intentional pre-1.0 API changes: handler construction requires runtime;
  handler no longer implements unwind-safety auto traits; Scope numeric
  discriminants change while OAuth wire strings remain stable.

## [0.1.0]

Initial server skeleton, configuration, discovery and scope-filtered registry.
