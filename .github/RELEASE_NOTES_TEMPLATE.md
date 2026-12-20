<!--
Release-notes template (step 3.11, ADR-0033 §4).

The `release` workflow attaches GitHub's auto-generated commit list and the
SBOM. Before publishing, edit the release body to follow this structure, so a
release is safe to apply and reversible — the point of the whole step. Keep it
short; link, don't repeat.

Versioning is SemVer; before 1.0 a release may change anything (SECURITY.md).
The human-readable change log is CHANGELOG.md (Keep a Changelog).
-->

# Mezgeb <version>

<One or two sentences: what this release is and why anyone would upgrade.>

## Highlights
- <The notable changes, each linking its ADR / roadmap step / PR.>

## Database migrations
- <Which migrations this release applies (e.g. 0026…0028), and whether any is a
  **contract** step that removes an old shape — call those out, since they must
  follow the release that stopped using it.>
- All migrations are expand/contract and lock-safe (`mezgeb-cli migrate --lint`).

## Upgrade
- Deploy with `scripts/deploy.sh --image <image>@<digest>` (health-gated,
  rolls back automatically). See `docs/runbooks/deploy.md`.
- **Verify the image signature before running it:**
  ```
  cosign verify <image>@<digest> \
    --certificate-identity-regexp '^https://github.com/<owner>/<repo>' \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com
  ```

## Rollback
- `scripts/deploy.sh --rollback` flips back to the previous version. A
  **contract** migration in this release is not undone by a rollback — note here
  if a rollback past this release needs the operator to act.

## Breaking changes
- <API or behaviour changes a client must know about, or "None.">

## Artifacts
- Image: `<image>@<digest>` (signed; SBOM attested)
- SBOM: attached (`mezgeb-<version>.sbom.spdx.json`)
