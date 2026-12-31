#!/usr/bin/env bash
# Runs the AWS test site from AWS CloudShell. See docs/AWS_DEPLOYMENT.md.
#   railpass.sh up                       create or update the site
#   railpass.sh admin EMAIL ACCOUNT_ID   make an account an administrator
#   railpass.sh down                     remove everything and stop the charges
set -euo pipefail
cd "$(dirname "$0")"

VERSION=1.17.3
SHA256=c020da3e2b9e6ab1484119034bfe4233aa2b1669fc10e2455edded020ccd0510
REGION=ap-south-1
NAME=railpass-staging
work="${TMPDIR:-/tmp}/railpass-$(id -u)"
export AWS_REGION=$REGION AWS_DEFAULT_REGION=$REGION AWS_PAGER="" CHECKPOINT_DISABLE=1
# CloudShell keeps only 1 GB between visits, so the large downloads stay outside it.
export TF_DATA_DIR="$work/terraform-data" PATH="$work:$PATH"

prepare() {
  mkdir -p "$work"
  if [[ $(terraform version 2>/dev/null) != *"v$VERSION"* ]]; then
    echo "Downloading Terraform $VERSION"
    curl -fsSL -o "$work/terraform.zip" "https://releases.hashicorp.com/terraform/$VERSION/terraform_${VERSION}_linux_amd64.zip"
    echo "$SHA256  $work/terraform.zip" | sha256sum -c --quiet
    unzip -oq "$work/terraform.zip" terraform -d "$work"
    rm "$work/terraform.zip"
  fi
  terraform init -input=false -lockfile=readonly >/dev/null
}

settings() {
  local account email
  account=$(aws sts get-caller-identity --query Account --output text)
  if [ ! -f terraform.tfvars ]; then
    read -rp "Email address for spending alerts: " email
    [[ $email =~ ^[^@\ \"]+@[^@\ \"]+\.[^@\ \"]+$ ]] || { echo "That is not an email address."; exit 1; }
    cat >terraform.tfvars <<EOF
account_id         = "$account"
alert_email        = "$email"
monthly_budget_usd = 60
app_copies         = 1
database_standby   = false
backup_days        = 1
keep_data          = false
public_site        = true
EOF
    echo "Saved the smallest public setup in terraform.tfvars."
  fi
}

build() {
  local id="" status size
  for image in app timetable; do
    aws ecr describe-images --repository-name $NAME --image-ids "imageTag=$image-$1" >/dev/null 2>&1 || status=missing
  done
  [ -n "${status:-}" ] || return 0
  # AWS decides how many machines of each size a new account may use, and that can be none.
  for size in MEDIUM SMALL LARGE; do
    id=$(aws codebuild start-build --project-name $NAME --compute-type-override "BUILD_GENERAL1_$size" \
      --environment-variables-override "name=RELEASE,value=$1" --query build.id --output text 2>"$work/error") && break
    id=""
    grep -q AccountLimitExceeded "$work/error" || { cat "$work/error"; exit 1; }
  done
  if [ -z "$id" ]; then
    echo "AWS does not let this account build yet, which happens to new accounts."
    echo "Open Service Quotas in the AWS console, choose AWS CodeBuild, and request 1 for"
    echo "\"Concurrently running builds for Linux/Medium environment\". Run this command again once AWS agrees."
    echo "The site is not running, so it costs nothing while you wait."
    exit 1
  fi
  echo "AWS is building the app. This takes several minutes."
  while status=$(aws codebuild batch-get-builds --ids "$id" --query 'builds[0].buildStatus' --output text) && [ "$status" = IN_PROGRESS ]; do
    printf .
    sleep 15
  done
  echo
  [ "$status" = SUCCEEDED ] || { echo "The build ended as $status. Read it with: aws logs tail /$NAME/build --since 1h"; exit 1; }
}

# run_task FAMILY [run-task options]
run_task() {
  local family=$1 cluster task code
  shift
  cluster=$(terraform output -raw cluster)
  task=$(aws ecs run-task --launch-type FARGATE --cluster "$cluster" --task-definition "$NAME-$family" \
    --network-configuration "awsvpcConfiguration={subnets=[$(terraform output -raw app_subnets)],securityGroups=[$(terraform output -raw app_security_group)],assignPublicIp=ENABLED}" \
    "$@" --query 'tasks[0].taskArn' --output text)
  [[ $task == arn:* ]] || { echo "AWS did not start the $family task."; exit 1; }
  aws ecs wait tasks-stopped --cluster "$cluster" --tasks "$task"
  code=$(aws ecs describe-tasks --cluster "$cluster" --tasks "$task" --query 'tasks[0].containers[0].exitCode' --output text)
  [ "$code" = 0 ] || { echo "The $family task failed. Read it with: aws logs tail /$NAME/app --since 1h"; exit 1; }
}

# AWS goes back to the last working version by itself, and then also calls the service stable.
wait_for_release() {
  local cluster
  cluster=$(terraform output -raw cluster)
  echo "Waiting for the site to start"
  if aws ecs wait services-stable --cluster "$cluster" --services app &&
    [ "$(aws ecs describe-services --cluster "$cluster" --services app --query 'services[0].taskDefinition' --output text)" = "$(terraform output -raw app_task)" ]; then
    return
  fi
  echo "This version did not start. An earlier version, if there was one, is still running. AWS says:"
  aws ecs describe-services --cluster "$cluster" --services app --query 'services[0].events[:5].message' --output text | tr '\t' '\n'
  echo "Read the app's own messages with: aws logs tail /$NAME/app --since 1h"
  exit 1
}

case "${1:-}" in
  up)
    release=$(git rev-parse HEAD)
    settings
    prepare
    # A new account does not have this role, and AWS needs some minutes before it can use it.
    # Made here, it is ready by the time the build ends.
    aws iam get-role --role-name AWSServiceRoleForECS >/dev/null 2>&1 ||
      aws iam create-service-linked-role --aws-service-name ecs.amazonaws.com >/dev/null
    echo "Creating the spending alert and the build machine"
    terraform apply -input=false -auto-approve -target=aws_budgets_budget.monthly \
      -target=aws_codebuild_project.app -target=aws_ecr_lifecycle_policy.app
    build "$release"
    # Saved so that a later `terraform apply` keeps this release running.
    echo "release = \"$release\"" >release.auto.tfvars
    echo "Read the plan, then type yes. Charges to your credits start here."
    terraform apply
    wait_for_release
    echo "Loading the Indian timetable"
    run_task timetable
    echo "Ready: $(terraform output -raw site)"
    ;;
  admin)
    [[ ${2:-} =~ ^[^@\ \"\\]+@[^@\ \"\\]+$ && ${3:-} =~ ^[0-9a-f-]{36}$ ]] || { echo "Usage: railpass.sh admin EMAIL ACCOUNT_ID"; exit 1; }
    prepare
    run_task admin --overrides "{\"containerOverrides\":[{\"name\":\"app\",\"command\":[\"grant-admin\",\"$2\",\"$3\"]}]}"
    echo "$2 is an administrator."
    ;;
  down)
    prepare
    echo "This deletes the site and all of its data. Type yes to continue."
    terraform destroy
    ;;
  *)
    sed -n '3,5s/^#   //p' "$0"
    exit 1
    ;;
esac
