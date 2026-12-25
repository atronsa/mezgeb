# The off-site, encrypted pgBackRest repository (ADR-0032 §5).
#
# Created in backup_region (the aliased provider), so a loss of the primary
# region does not take the backups with it. pgBackRest encrypts the repository
# itself with aes-256-cbc (repo1-cipher-type, passphrase from Secrets Manager);
# bucket-level SSE here is defence in depth. Public access is fully blocked and
# plaintext (non-TLS) access is denied by policy.

resource "aws_s3_bucket" "backups" {
  provider = aws.backup
  bucket   = "${local.name}-backups-${data.aws_caller_identity.current.account_id}"
  tags     = { Name = "${local.name}-backups" }
}

resource "aws_s3_bucket_versioning" "backups" {
  provider = aws.backup
  bucket   = aws_s3_bucket.backups.id
  versioning_configuration {
    status = "Enabled"
  }
}

resource "aws_s3_bucket_server_side_encryption_configuration" "backups" {
  provider = aws.backup
  bucket   = aws_s3_bucket.backups.id
  rule {
    apply_server_side_encryption_by_default {
      sse_algorithm = "AES256"
    }
    bucket_key_enabled = true
  }
}

resource "aws_s3_bucket_public_access_block" "backups" {
  provider                = aws.backup
  bucket                  = aws_s3_bucket.backups.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}

# Retention is primarily pgBackRest's job (repo1-retention-full/diff in
# pgbackrest.conf). This lifecycle only reaps old *noncurrent* object versions
# left by versioning and aborts stuck multipart uploads, so the bucket does not
# grow without bound.
resource "aws_s3_bucket_lifecycle_configuration" "backups" {
  provider = aws.backup
  bucket   = aws_s3_bucket.backups.id

  rule {
    id     = "expire-noncurrent"
    status = "Enabled"
    filter {}
    noncurrent_version_expiration {
      noncurrent_days = 30
    }
    abort_incomplete_multipart_upload {
      days_after_initiation = 7
    }
  }
}

# Refuse any non-TLS request to the repository.
resource "aws_s3_bucket_policy" "backups_tls_only" {
  provider = aws.backup
  bucket   = aws_s3_bucket.backups.id
  policy = jsonencode({
    Version = "2012-10-17"
    Statement = [{
      Sid       = "DenyInsecureTransport"
      Effect    = "Deny"
      Principal = "*"
      Action    = "s3:*"
      Resource = [
        aws_s3_bucket.backups.arn,
        "${aws_s3_bucket.backups.arn}/*",
      ]
      Condition = {
        Bool = { "aws:SecureTransport" = "false" }
      }
    }]
  })
  depends_on = [aws_s3_bucket_public_access_block.backups]
}
