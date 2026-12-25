# Instance roles — least privilege, so no long-lived keys sit on the hosts
# (ADR-0034: credentials from a secret manager / instance role, never in git or
# baked into the image). Both roles also get SSM core, so operators can open a
# shell through Session Manager without relying on the SSH key.

data "aws_iam_policy_document" "ec2_assume" {
  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["ec2.amazonaws.com"]
    }
  }
}

# --- Database host role -----------------------------------------------------
resource "aws_iam_role" "db" {
  name               = "${local.name}-db"
  assume_role_policy = data.aws_iam_policy_document.ec2_assume.json
}

data "aws_iam_policy_document" "db" {
  # pgBackRest reads and writes the off-site repository with the instance role,
  # so no S3 access keys are stored anywhere (deploy/backup/README.md).
  statement {
    sid       = "BackupRepoList"
    actions   = ["s3:ListBucket", "s3:GetBucketLocation"]
    resources = [aws_s3_bucket.backups.arn]
  }
  statement {
    sid       = "BackupRepoObjects"
    actions   = ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"]
    resources = ["${aws_s3_bucket.backups.arn}/*"]
  }
  # The repository cipher passphrase and the role passwords needed to bootstrap
  # the cluster.
  statement {
    sid     = "ReadDbSecrets"
    actions = ["secretsmanager:GetSecretValue"]
    resources = [
      aws_secretsmanager_secret.this["pgbackrest/cipher-pass"].arn,
      aws_secretsmanager_secret.this["db/owner-dsn"].arn,
      aws_secretsmanager_secret.this["db/app-dsn"].arn,
      aws_secretsmanager_secret.this["db/readonly-dsn"].arn,
    ]
  }
}

resource "aws_iam_role_policy" "db" {
  name   = "db"
  role   = aws_iam_role.db.id
  policy = data.aws_iam_policy_document.db.json
}

resource "aws_iam_role_policy_attachment" "db_ssm" {
  role       = aws_iam_role.db.name
  policy_arn = "arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore"
}

resource "aws_iam_instance_profile" "db" {
  name = "${local.name}-db"
  role = aws_iam_role.db.name
}

# --- App / proxy host role --------------------------------------------------
resource "aws_iam_role" "app" {
  name               = "${local.name}-app"
  assume_role_policy = data.aws_iam_policy_document.ec2_assume.json
}

data "aws_iam_policy_document" "app" {
  # Pull the signed image from ECR (by digest; ADR-0033 §1).
  statement {
    sid       = "EcrAuth"
    actions   = ["ecr:GetAuthorizationToken"]
    resources = ["*"]
  }
  statement {
    sid = "EcrPull"
    actions = [
      "ecr:BatchGetImage",
      "ecr:GetDownloadUrlForLayer",
      "ecr:BatchCheckLayerAvailability",
    ]
    resources = [aws_ecr_repository.api.arn]
  }
  # deploy.sh needs the owner DSN (migrate) and the app DSN; the service needs
  # the app DSN, the readonly DSN (/metrics) and the signing key.
  statement {
    sid     = "ReadAppSecrets"
    actions = ["secretsmanager:GetSecretValue"]
    resources = concat(
      [
        aws_secretsmanager_secret.this["db/owner-dsn"].arn,
        aws_secretsmanager_secret.this["db/app-dsn"].arn,
        aws_secretsmanager_secret.this["db/readonly-dsn"].arn,
        aws_secretsmanager_secret.this["signing-key"].arn,
      ],
      var.offline_payments ? [aws_secretsmanager_secret.this["offline-issuer-key"].arn] : [],
    )
  }
}

resource "aws_iam_role_policy" "app" {
  name   = "app"
  role   = aws_iam_role.app.id
  policy = data.aws_iam_policy_document.app.json
}

resource "aws_iam_role_policy_attachment" "app_ssm" {
  role       = aws_iam_role.app.name
  policy_arn = "arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore"
}

resource "aws_iam_instance_profile" "app" {
  name = "${local.name}-app"
  role = aws_iam_role.app.name
}
