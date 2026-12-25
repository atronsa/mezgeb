# The two hosts.
#
#   db   — self-managed PostgreSQL 18 + pgBackRest (ADR-0032). A native install,
#          not a container, because archive_command runs pgBackRest in the
#          server's own environment (deploy/backup/README.md). A dedicated gp3
#          volume holds the data directory.
#   app  — Docker host running the nginx blue/green proxy and, when
#          enable_monitoring is set, Prometheus + Grafana. scripts/deploy.sh
#          starts and swaps the mezgeb-api colours on this host against the
#          external db host (ADR-0033 §5).
#
# cloud-init does the mechanical, secret-free groundwork (packages, Docker, the
# data volume, the rendered pgBackRest config, ECR login). Everything that needs
# a secret value or real data — setting secret values, creating roles from
# db/init, stanza-create and the first backup, migrate, and the actual
# `deploy.sh --image <digest>` — is the runbook (docs/runbooks/aws-reference-env.md),
# by the operator. user_data stays well under the 16 KiB limit; the proxy,
# monitoring and observability files are copied to the app host by the runbook,
# not embedded here.

# --- Database host ----------------------------------------------------------
resource "aws_instance" "db" {
  ami                    = data.aws_ami.debian.id
  instance_type          = var.db_instance_type
  subnet_id              = aws_subnet.public.id
  vpc_security_group_ids = [aws_security_group.db.id]
  iam_instance_profile   = aws_iam_instance_profile.db.name
  key_name               = var.key_name

  # Root volume for the OS only; PostgreSQL data lives on the attached volume.
  root_block_device {
    volume_type = "gp3"
    volume_size = 20
    encrypted   = true
  }

  user_data = templatefile("${path.module}/cloud-init/db.sh.tftpl", {
    project       = var.project
    environment   = var.environment
    name          = local.name
    region        = var.region
    backup_bucket = aws_s3_bucket.backups.bucket
    backup_region = var.backup_region
    cipher_secret = aws_secretsmanager_secret.this["pgbackrest/cipher-pass"].name
    data_device   = "/dev/nvme1n1"
    # Debian/PGDG cluster path (differs from the laptop demo's container path
    # /var/lib/postgresql/18/data); the mounted volume holds the whole cluster.
    pg_data_dir     = "/var/lib/postgresql/18/main"
    app_subnet_cidr = aws_subnet.public.cidr_block
  })

  metadata_options {
    http_tokens   = "required" # IMDSv2 only
    http_endpoint = "enabled"
  }

  tags = { Name = "${local.name}-db" }
}

resource "aws_ebs_volume" "db_data" {
  availability_zone = aws_instance.db.availability_zone
  size              = var.db_data_volume_gb
  type              = "gp3"
  encrypted         = true
  tags              = { Name = "${local.name}-db-data" }
}

resource "aws_volume_attachment" "db_data" {
  device_name = "/dev/sdf" # surfaces as /dev/nvme1n1 on Nitro instances
  volume_id   = aws_ebs_volume.db_data.id
  instance_id = aws_instance.db.id
}

# --- App / proxy host -------------------------------------------------------
resource "aws_instance" "app" {
  ami                    = data.aws_ami.debian.id
  instance_type          = var.app_instance_type
  subnet_id              = aws_subnet.public.id
  vpc_security_group_ids = [aws_security_group.app.id]
  iam_instance_profile   = aws_iam_instance_profile.app.name
  key_name               = var.key_name

  root_block_device {
    volume_type = "gp3"
    volume_size = 30
    encrypted   = true
  }

  user_data = templatefile("${path.module}/cloud-init/app.sh.tftpl", {
    region  = var.region
    ecr_url = aws_ecr_repository.api.repository_url
    db_host = aws_instance.db.private_ip
    name    = local.name
  })

  metadata_options {
    http_tokens   = "required"
    http_endpoint = "enabled"
  }

  tags = { Name = "${local.name}-app" }
}
