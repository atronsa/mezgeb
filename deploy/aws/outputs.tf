# What the operator needs to carry on in the runbook. No secret values are
# output — only names/ARNs of the secret containers.

output "app_public_ip" {
  description = "App/proxy host public IP. The API is served on :8080; Prometheus :9090 and Grafana :3000 when enable_monitoring is set."
  value       = aws_instance.app.public_ip
}

output "app_private_ip" {
  description = "App host private IP (what Prometheus and the proxy use on the VPC network)."
  value       = aws_instance.app.private_ip
}

output "db_public_ip" {
  description = "Database host public IP (SSH / admin only; PostgreSQL is not reachable from the internet)."
  value       = aws_instance.db.public_ip
}

output "db_private_ip" {
  description = "Database host private IP. Build the DSNs against this host:5432 (mezgeb_app, mezgeb_owner, mezgeb_readonly)."
  value       = aws_instance.db.private_ip
}

output "ecr_repository_url" {
  description = "Push the signed mezgeb-api image here; deploy it by digest (ADR-0033 §1)."
  value       = aws_ecr_repository.api.repository_url
}

output "backup_bucket" {
  description = "The off-site pgBackRest repository bucket (in backup_region)."
  value       = aws_s3_bucket.backups.bucket
}

output "backup_region" {
  value = var.backup_region
}

output "secret_names" {
  description = "Secrets Manager entries to populate with `aws secretsmanager put-secret-value` before first deploy."
  value       = [for s in aws_secretsmanager_secret.this : s.name]
}

output "ssh_hint" {
  description = "How to reach the hosts."
  value       = "ssh admin@${aws_instance.app.public_ip}  (Debian default user is 'admin'); or use SSM Session Manager. DB host: ssh admin@${aws_instance.db.public_ip}"
}
