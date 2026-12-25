# Network for the reference/staging stack.
#
# One VPC, one public subnet. Both hosts sit in the public subnet with
# IGW-routed egress and no NAT gateway — the cheapest layout that still reaches
# the OFF-SITE (cross-region) backup bucket, ECR and Secrets Manager, which a
# same-region S3 gateway endpoint cannot serve. The database is not exposed to
# the internet: its security group accepts 5432 only from the app host and SSH
# only from operator_cidr (see below). For production, move the database to a
# private subnet with interface endpoints; this is called out in README.md.

resource "aws_vpc" "main" {
  cidr_block           = var.vpc_cidr
  enable_dns_support   = true
  enable_dns_hostnames = true
  tags                 = { Name = local.name }
}

resource "aws_internet_gateway" "main" {
  vpc_id = aws_vpc.main.id
  tags   = { Name = local.name }
}

resource "aws_subnet" "public" {
  vpc_id                  = aws_vpc.main.id
  cidr_block              = cidrsubnet(var.vpc_cidr, 8, 1)
  availability_zone       = data.aws_availability_zones.available.names[0]
  map_public_ip_on_launch = true
  tags                    = { Name = "${local.name}-public" }
}

resource "aws_route_table" "public" {
  vpc_id = aws_vpc.main.id
  route {
    cidr_block = "0.0.0.0/0"
    gateway_id = aws_internet_gateway.main.id
  }
  tags = { Name = "${local.name}-public" }
}

resource "aws_route_table_association" "public" {
  subnet_id      = aws_subnet.public.id
  route_table_id = aws_route_table.public.id
}

# --- Security groups --------------------------------------------------------

# App / proxy host: public API port and (optionally) the monitoring ports, plus
# SSH — all only from operator_cidr.
resource "aws_security_group" "app" {
  name        = "${local.name}-app"
  description = "mezgeb app/proxy host"
  vpc_id      = aws_vpc.main.id
  tags        = { Name = "${local.name}-app" }
}

resource "aws_vpc_security_group_ingress_rule" "app_api" {
  security_group_id = aws_security_group.app.id
  description       = "public API (nginx proxy -> active mezgeb-api colour)"
  cidr_ipv4         = var.operator_cidr
  from_port         = 8080
  to_port           = 8080
  ip_protocol       = "tcp"
}

resource "aws_vpc_security_group_ingress_rule" "app_ssh" {
  security_group_id = aws_security_group.app.id
  description       = "SSH"
  cidr_ipv4         = var.operator_cidr
  from_port         = 22
  to_port           = 22
  ip_protocol       = "tcp"
}

resource "aws_vpc_security_group_ingress_rule" "app_prometheus" {
  count             = var.enable_monitoring ? 1 : 0
  security_group_id = aws_security_group.app.id
  description       = "Prometheus UI"
  cidr_ipv4         = var.operator_cidr
  from_port         = 9090
  to_port           = 9090
  ip_protocol       = "tcp"
}

resource "aws_vpc_security_group_ingress_rule" "app_grafana" {
  count             = var.enable_monitoring ? 1 : 0
  security_group_id = aws_security_group.app.id
  description       = "Grafana UI"
  cidr_ipv4         = var.operator_cidr
  from_port         = 3000
  to_port           = 3000
  ip_protocol       = "tcp"
}

resource "aws_vpc_security_group_egress_rule" "app_all" {
  security_group_id = aws_security_group.app.id
  description       = "all egress (ECR, Secrets Manager, package mirrors)"
  cidr_ipv4         = "0.0.0.0/0"
  ip_protocol       = "-1"
}

# Database host: PostgreSQL only from the app host, SSH from operator_cidr.
# Prometheus scrapes the service's /metrics on the app host, not the database,
# so no metrics port is opened here.
resource "aws_security_group" "db" {
  name        = "${local.name}-db"
  description = "mezgeb database host (self-managed PostgreSQL + pgBackRest)"
  vpc_id      = aws_vpc.main.id
  tags        = { Name = "${local.name}-db" }
}

resource "aws_vpc_security_group_ingress_rule" "db_postgres" {
  security_group_id            = aws_security_group.db.id
  description                  = "PostgreSQL from the app host only"
  referenced_security_group_id = aws_security_group.app.id
  from_port                    = 5432
  to_port                      = 5432
  ip_protocol                  = "tcp"
}

resource "aws_vpc_security_group_ingress_rule" "db_ssh" {
  security_group_id = aws_security_group.db.id
  description       = "SSH"
  cidr_ipv4         = var.operator_cidr
  from_port         = 22
  to_port           = 22
  ip_protocol       = "tcp"
}

resource "aws_vpc_security_group_egress_rule" "db_all" {
  security_group_id = aws_security_group.db.id
  description       = "all egress (off-site S3 backup, Secrets Manager, package mirrors)"
  cidr_ipv4         = "0.0.0.0/0"
  ip_protocol       = "-1"
}
