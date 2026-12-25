# Secret CONTAINERS only — no real secret values live in Terraform or in git
# (ADR-0034). Terraform creates each secret with a placeholder and then ignores
# its value forever (lifecycle.ignore_changes), so the operator sets the real
# value once with `aws secretsmanager put-secret-value` (see README.md / the
# runbook) and Terraform never reads, prints or overwrites it.
#
# The hosts read these at boot through their instance roles (iam.tf). The values
# are:
#   db/owner-dsn     full DSN as mezgeb_owner    (migrations; deploy.sh MEZGEB_OWNER_URL)
#   db/app-dsn       full DSN as mezgeb_app       (the service;   MEZGEB_DATABASE_URL)
#   db/readonly-dsn  full DSN as mezgeb_readonly  (/metrics;      MEZGEB_METRICS_DATABASE_URL)
#   pgbackrest/cipher-pass   repository encryption passphrase (PGBACKREST_REPO1_CIPHER_PASS)
#   signing-key      Ed25519 signing key hex      (MEZGEB_SIGNING_KEY_FILE contents)
#   offline-issuer-key  P-256 offline-issuer hex  (optional; MEZGEB_OFFLINE_ISSUER_KEY_FILE)

locals {
  secret_names = concat(
    [
      "db/owner-dsn",
      "db/app-dsn",
      "db/readonly-dsn",
      "pgbackrest/cipher-pass",
      "signing-key",
    ],
    var.offline_payments ? ["offline-issuer-key"] : [],
  )
}

resource "aws_secretsmanager_secret" "this" {
  for_each                = toset(local.secret_names)
  name                    = "${local.name}/${each.value}"
  description             = "mezgeb ${var.environment}: ${each.value} (value set out of band; Terraform holds only the container)"
  recovery_window_in_days = 7
}

# Placeholder version so references resolve; its content is never managed again.
resource "aws_secretsmanager_secret_version" "placeholder" {
  for_each      = aws_secretsmanager_secret.this
  secret_id     = each.value.id
  secret_string = "PLACEHOLDER-set-with-put-secret-value"

  lifecycle {
    ignore_changes = [secret_string]
  }
}
