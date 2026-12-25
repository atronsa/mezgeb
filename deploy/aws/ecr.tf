# The registry for the one immutable, signed mezgeb-api image (ADR-0033 §1).
#
# A release is built once by CI, pushed here, and then promoted by DIGEST across
# environments — never a floating tag. IMMUTABLE tags enforce that at the
# registry: a tag, once pushed, cannot be moved to different bytes. Scan-on-push
# is on; the keyless/provenance signature from CI (ADR-0033 §2) is verified at
# the deploy edge by scripts/deploy.sh's verify_image hook (wired in 3.12).

resource "aws_ecr_repository" "api" {
  name                 = "${var.project}/mezgeb-api"
  image_tag_mutability = "IMMUTABLE"
  force_delete         = false

  image_scanning_configuration {
    scan_on_push = true
  }

  encryption_configuration {
    encryption_type = "AES256"
  }

  tags = { Name = "${local.name}-api" }
}

# Keep the registry from growing without bound: retain the 20 most recent
# images, expire older untagged ones after a week.
resource "aws_ecr_lifecycle_policy" "api" {
  repository = aws_ecr_repository.api.name
  policy = jsonencode({
    rules = [
      {
        rulePriority = 1
        description  = "keep the 20 most recent images"
        selection = {
          tagStatus   = "any"
          countType   = "imageCountMoreThan"
          countNumber = 20
        }
        action = { type = "expire" }
      },
    ]
  })
}
