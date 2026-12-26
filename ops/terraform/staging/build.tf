# Builds the images inside AWS, so nobody needs Docker or a stored key.
# Start it with RELEASE set to a full commit. railpass.sh does this.
resource "aws_cloudwatch_log_group" "build" {
  name              = "/${local.name}/build"
  retention_in_days = 14
}

data "aws_iam_policy_document" "build" {
  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["codebuild.amazonaws.com"]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:SourceAccount"
      values   = [var.account_id]
    }
  }
}

resource "aws_iam_role" "build" {
  name               = "${local.name}-build"
  assume_role_policy = data.aws_iam_policy_document.build.json
}

resource "aws_iam_role_policy" "build" {
  name = "build"
  role = aws_iam_role.build.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [
    { Effect = "Allow", Action = "ecr:GetAuthorizationToken", Resource = "*" },
    { Effect = "Allow", Action = [
      "ecr:BatchCheckLayerAvailability", "ecr:BatchGetImage", "ecr:CompleteLayerUpload", "ecr:DescribeImages",
      "ecr:GetDownloadUrlForLayer", "ecr:InitiateLayerUpload", "ecr:PutImage", "ecr:UploadLayerPart",
    ], Resource = aws_ecr_repository.app.arn },
    { Effect = "Allow", Action = ["logs:CreateLogStream", "logs:PutLogEvents"], Resource = "${aws_cloudwatch_log_group.build.arn}:*" },
  ] })
}

resource "aws_codebuild_project" "app" {
  name                   = local.name
  description            = "Builds one commit into the app and timetable images"
  service_role           = aws_iam_role.build.arn
  build_timeout          = 60
  concurrent_build_limit = 1
  artifacts { type = "NO_ARTIFACTS" }
  environment {
    type            = "LINUX_CONTAINER"
    compute_type    = "BUILD_GENERAL1_MEDIUM"
    image           = "aws/codebuild/amazonlinux-x86_64-standard:6.0"
    privileged_mode = true # Docker needs it.
    dynamic "environment_variable" {
      for_each = { REPOSITORY = aws_ecr_repository.app.repository_url, NAME = aws_ecr_repository.app.name, SOURCE = var.source_repository, RELEASE = "" }
      content {
        name  = environment_variable.key
        value = environment_variable.value
      }
    }
  }
  source {
    type = "NO_SOURCE"
    buildspec = yamlencode({ version = 0.2, env = { shell = "bash" }, phases = { build = { commands = [
      "(\n${file("${path.module}/build.sh")}\n)",
    ] } } })
  }
  logs_config {
    cloudwatch_logs { group_name = aws_cloudwatch_log_group.build.name }
  }
  depends_on = [aws_iam_role_policy.build]
}
