#!/usr/bin/env bash
# Runs the AWS test site from AWS CloudShell. See docs/AWS_DEPLOYMENT.md.
#   railpass.sh up                       create or update the site
#   railpass.sh status                   show whether the site runs and what it cost this month
#   railpass.sh admin EMAIL ACCOUNT_ID   make an account an administrator
#   railpass.sh down                     remove everything and stop the charges
#   railpass.sh unlock                   continue after a CloudShell closed halfway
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

mkdir -p "$work"
exec 9>"$work/lock"
flock -n 9 || { echo "Another railpass.sh is still running in this CloudShell."; exit 1; }

prepare() {
  if has_record terraform.tfstate.tflock; then
    echo "Another deployment is running, or a CloudShell closed halfway through one."
    echo "If you are sure that none is running, run railpass.sh unlock and then this again."
    exit 1
  fi
  if [[ $(terraform version 2>/dev/null) != *"v$VERSION"* ]]; then
    echo "Downloading Terraform $VERSION"
    curl -fsSL -o "$work/terraform.zip" "https://releases.hashicorp.com/terraform/$VERSION/terraform_${VERSION}_linux_amd64.zip"
    echo "$SHA256  $work/terraform.zip" | sha256sum -c --quiet
    unzip -oq "$work/terraform.zip" terraform -d "$work"
    rm "$work/terraform.zip"
  fi
  terraform init -input=false -lockfile=readonly -reconfigure -backend-config="bucket=$bucket" >/dev/null
}

# The record of what exists, and the settings, live in private storage in the same AWS account.
# CloudShell deletes its own files after 120 days, and removing the site by hand is slow.
find_records() {
  account=$(aws sts get-caller-identity --query Account --output text)
  bucket="$NAME-records-$account" records=""
  aws s3api head-bucket --bucket "$bucket" --expected-bucket-owner "$account" >/dev/null 2>&1 || return 1
  # Never guess when AWS does not answer. The defaults would open a private site to everyone.
  records=$(aws s3api list-objects-v2 --bucket "$bucket" --query 'Contents[].Key' --output text) || unread
  if has_record release.auto.tfvars; then fetch release.auto.tfvars release.auto.tfvars; fi
  if has_record terraform.tfvars; then
    fetch terraform.tfvars "$work/saved.tfvars"
    # `last` is what this folder knew before, so an edit made here is told apart from one made elsewhere.
    if [ -f terraform.tfvars ] && ! cmp -s "$work/saved.tfvars" terraform.tfvars && ! cmp -s "$work/saved.tfvars" .last.tfvars; then
      echo "The settings were changed somewhere else. To use those, delete $PWD/terraform.tfvars and run this again."
      exit 1
    fi
    [ -f terraform.tfvars ] || cp "$work/saved.tfvars" terraform.tfvars
    cp "$work/saved.tfvars" .last.tfvars
  fi
}
has_record() { [[ " ${records//[[:space:]]/ } " == *" $1 "* ]]; }
fetch() { aws s3 cp --only-show-errors "s3://$bucket/$1" "$2" || unread; }
unread() { echo "Your saved settings could not be read, so nothing was changed. Run this again in a minute."; exit 1; }

need_site() {
  find_records && [ -f terraform.tfvars ] || { echo "There is no Railpass site in this AWS account."; exit 1; }
}

settings() {
  local email
  if ! find_records; then
    # New buckets are private and encrypted. Versions keep a damaged record recoverable.
    aws s3api create-bucket --bucket "$bucket" --create-bucket-configuration "LocationConstraint=$REGION" >/dev/null
    aws s3api put-bucket-versioning --bucket "$bucket" --versioning-configuration Status=Enabled
  fi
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
  aws s3 cp --only-show-errors terraform.tfvars "s3://$bucket/terraform.tfvars"
  cp terraform.tfvars .last.tfvars
}

# ask COMMAND...: a status question. One lost answer must not abandon work that is still going on.
ask() {
  local _
  for _ in 1 2 3 4 5; do
    "$@" && return
    sleep "${POLL_SECONDS:-15}"
  done
  return 1
}
no_answer() { echo "AWS stopped answering, but the work may still be going on. Run this again in some minutes."; exit 1; }

build() {
  local id="" builds status size
  for image in app timetable; do
    aws ecr describe-images --repository-name $NAME --image-ids "imageTag=$image-$1" >/dev/null 2>&1 || status=missing
  done
  [ -n "${status:-}" ] || return 0
  # An earlier run of this script may have started this build before its CloudShell closed.
  builds=$(aws codebuild list-builds-for-project --project-name $NAME --query 'ids[:5]' --output text)
  if [[ $builds == *:* ]]; then
    # shellcheck disable=SC2086 # One word for each build.
    id=$(aws codebuild batch-get-builds --ids $builds --output text --query \
      "builds[?buildStatus=='IN_PROGRESS' && environment.environmentVariables[?name=='RELEASE' && value=='$1']].id | [0]")
    [ "$id" != None ] || id=""
  fi
  # AWS decides how many machines of each size a new account may use, and that can be none.
  # The small one comes last, because its 3 GB of memory is tight for compiling the app.
  for size in MEDIUM LARGE SMALL; do
    [ -z "$id" ] || break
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
  echo "AWS is building the app. This takes several minutes, at about 1 cent of your credits each."
  while :; do
    status=$(ask aws codebuild batch-get-builds --ids "$id" --query 'builds[0].buildStatus' --output text) || no_answer
    [ "$status" = IN_PROGRESS ] || break
    printf .
    sleep "${POLL_SECONDS:-15}"
  done
  echo
  [ "$status" = SUCCEEDED ] || { echo "The build ended as $status. Read it with: aws logs tail /$NAME/build --since 1h"; exit 1; }
}

# run_task FAMILY [run-task options]
run_task() {
  local family=$1 cluster task state code reason
  shift
  cluster=$(terraform output -raw cluster)
  task=$(aws ecs run-task --launch-type FARGATE --cluster "$cluster" --task-definition "$NAME-$family" \
    --network-configuration "awsvpcConfiguration={subnets=[$(terraform output -raw app_subnets)],securityGroups=[$(terraform output -raw app_security_group)],assignPublicIp=ENABLED}" \
    "$@" --query 'tasks[0].taskArn' --output text)
  [[ $task == arn:* ]] || { echo "AWS did not start the $family task."; exit 1; }
  # `aws ecs wait` gives up after ten minutes, and the whole timetable can take longer on a small database.
  while :; do
    state=$(ask aws ecs describe-tasks --cluster "$cluster" --tasks "$task" \
      --query 'tasks[0].[lastStatus,containers[0].exitCode,stoppedReason]' --output text) || no_answer
    [[ $state != STOPPED* ]] || break
    printf .
    sleep "${POLL_SECONDS:-15}"
  done
  echo
  IFS=$'\t' read -r _ code reason <<<"$state"
  [ "$code" = 0 ] || { echo "The $family task failed: $reason"; echo "Read it with: aws logs tail /$NAME/app --since 1h"; exit 1; }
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
    aws s3 cp --only-show-errors release.auto.tfvars "s3://$bucket/release.auto.tfvars"
    echo "Read the plan, then type yes. The site uses your credits from then on."
    echo "Then press Enter now and then. CloudShell closes after 20 minutes without a key press."
    terraform apply
    wait_for_release
    echo "Loading the Indian timetable"
    # Repeating this is safe, because it replaces the whole timetable in one step.
    (run_task timetable) || { echo "The site is online but may have no trains yet. Run this command again to load them."; exit 1; }
    echo "Ready: $(terraform output -raw site)"
    ;;
  admin)
    [[ ${2:-} =~ ^[^@\ \"\\]+@[^@\ \"\\]+$ && ${3:-} =~ ^[0-9a-f-]{36}$ ]] || { echo "Usage: railpass.sh admin EMAIL ACCOUNT_ID"; exit 1; }
    need_site
    prepare
    run_task admin --overrides "{\"containerOverrides\":[{\"name\":\"app\",\"command\":[\"grant-admin\",\"$2\",\"$3\"]}]}"
    echo "$2 is an administrator."
    ;;
  down)
    need_site
    prepare
    echo "This deletes the site and all of its data. Type yes to continue."
    # CloudFront lets go of the network late, which can make the first attempt fail.
    terraform destroy || { echo "Not everything is removed yet, so charges continue. Wait ten minutes and run this again."; exit 1; }
    echo "The site is removed. A private bucket named $bucket keeps your settings, for less than a cent a month."
    ;;
  status)
    need_site
    prepare
    # On its own line, so a failed read stops here and never looks like an empty site.
    resources=$(terraform state list)
    if [ -z "$resources" ]; then
      echo "Nothing is running. AWS shows this month's earlier costs under Billing."
      exit
    fi
    if ! site=$(terraform output -raw site 2>/dev/null) || ! cluster=$(terraform output -raw cluster 2>/dev/null); then
      echo "Only part of the site exists, and it may be charged. Run up to finish it, or down to remove it."
    else
      read -r running wanted < <(aws ecs describe-services --cluster "$cluster" --services app \
        --query 'services[0].[runningCount,desiredCount]' --output text) || true
      echo "$site"
      echo "${running:-Unknown} of ${wanted:-unknown} app copies are running."
    fi
    spent=$(aws budgets describe-budget --account-id "$account" --budget-name $NAME \
      --query Budget.CalculatedSpend.ActualSpend.Amount --output text) || spent=unknown
    # AWS counts the whole account and adds costs some hours late.
    echo "Used this month, before credits: $spent USD. The newest hours are not counted yet."
    ;;
  unlock)
    need_site
    aws s3 rm --only-show-errors "s3://$bucket/terraform.tfstate.tflock"
    echo "Unlocked."
    ;;
  *)
    sed -n '3,7s/^#   //p' "${0##*/}"
    exit 1
    ;;
esac
