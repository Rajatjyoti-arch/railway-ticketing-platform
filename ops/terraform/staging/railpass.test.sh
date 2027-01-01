#!/usr/bin/env bash
# Runs railpass.sh against imitations of `aws` and `terraform`. No account is contacted.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
box=$(mktemp -d)
trap 'rm -rf "$box"' EXIT
mkdir -p "$box/bin" "$box/site"
export POLL_SECONDS=0 STORE="$box/store" LOG="$box/calls" TMPDIR="$box/tmp" PATH="$box/bin:$PATH"
mkdir -p "$TMPDIR"

cat >"$box/bin/terraform" <<'STUB'
#!/usr/bin/env bash
echo "terraform $*" >>"$LOG"
case "$1" in
  version) echo "Terraform v1.17.3" ;;
  state) [ "${EXISTS:-all}" != unread ] || exit 1; [ "${EXISTS:-all}" = none ] || echo aws_budgets_budget.monthly ;;
  output) [ "${EXISTS:-all}" = all ] || [ "${EXISTS:-all}$3" = partsite ] && echo "test-$3" ;;
  destroy) [ "${REMOVED:-yes}" = yes ] ;;
esac
STUB
# Each test says what AWS answers by setting a variable.
cat >"$box/bin/aws" <<'STUB'
#!/usr/bin/env bash
echo "aws $*" >>"$LOG"
case "$1 $2" in
  "sts get-caller-identity") echo 123456789012 ;;
  "s3api head-bucket") [ -d "$STORE" ] ;;
  "s3api create-bucket") mkdir "$STORE" ;;
  "s3api list-objects-v2") [ "${STORAGE:-up}" != unlisted ] && ls "$STORE" ;;
  "s3 cp")
    [[ ${STORAGE:-up} != unread || $4 != s3:* ]] || exit 1
    from=${4/#s3:*\//$STORE/} to=${5/#s3:*\//$STORE/}
    cp "$from" "$to" ;;
  "s3 rm") rm "$STORE/${4##*/}" ;;
  "budgets describe-budget") echo 12.34 ;;
  "iam get-role") [ "${ACCOUNT:-new}" = used ] ;;
  "ecr describe-images") [ "${IMAGES:-built}" = built ] ;;
  "codebuild start-build")
    [[ " ${MACHINES:-MEDIUM} " == *" $(sed 's/.*BUILD_GENERAL1_\([A-Z]*\).*/\1/' <<<"$*") "* ]] && echo build:1 && exit
    echo "An error occurred (${REFUSAL:-AccountLimitExceededException}): refused" >&2
    exit 254 ;;
  "codebuild list-builds-for-project") echo "${RUNS:-}" ;;
  "codebuild batch-get-builds")
    [[ "$*" != *IN_PROGRESS* ]] || { echo "${UNFINISHED:-None}"; exit; }
    echo "${BUILD:-SUCCEEDED}" ;;
  "ecs run-task") echo "arn:aws:ecs:task/1" ;;
  "ecs wait") [ "$3" != services-stable ] || [ "${STABLE:-yes}" = yes ] ;;
  "ecs describe-services")
    case "$*" in
      *runningCount*) printf '1\t1\n' ;;
      *events*) printf 'first event\tsecond event\n' ;;
      *) echo "${RUNNING:-test-app_task}" ;;
    esac ;;
  "ecs describe-tasks")
    [ "$(grep -c "ecs describe-tasks" "$LOG")" -gt "${LOST:-0}" ] || exit 255
    if [ "$(grep -c "ecs describe-tasks" "$LOG")" -le "${BUSY:-0}" ]; then
      printf 'RUNNING\tNone\tNone\n'
    else
      printf 'STOPPED\t%s\t%s\n' "${EXIT_CODE:-0}" "Essential container in task exited"
    fi ;;
esac
STUB
chmod +x "$box"/bin/*

# A fresh copy for each test, inside a repository of its own as the script reads the commit.
fresh() {
  [ "${1:-}" = keep-records ] || rm -rf "$STORE"
  rm -rf "$box/site"
  mkdir "$box/site"
  cp "$here/railpass.sh" "$box/site/"
  git -C "$box/site" init -q
  git -C "$box/site" -c user.name=t -c user.email=t@example.com commit -q --allow-empty -m test
  : >"$LOG"
}
fail() { echo "FAILED: $1"; echo "--- output"; cat "$box/out"; echo "--- calls"; cat "$LOG"; exit 1; }
# try EXPECTED_STATUS ARGUMENTS...   (answers come from ANSWERS)
try() {
  local expected=$1 status=0
  shift
  printf '%s' "${ANSWERS:-}" | (cd "$box" && bash site/railpass.sh "$@") >"$box/out" 2>&1 || status=$?
  [ "$status" = "$expected" ] || fail "expected status $expected, got $status"
}
called() { grep -qF -- "$1" "$LOG" || fail "should have run: $1"; }
never() { ! grep -qF -- "$1" "$LOG" || fail "should not have run: $1"; }
says() { grep -qF -- "$1" "$box/out" || fail "should have said: $1"; }

fresh
ANSWERS=$'owner@example.com\n' try 0 up
says "Ready: test-site"
called "Status=Enabled"
called "-backend-config=bucket=railpass-staging-records-123456789012"
called "terraform apply -input=false -auto-approve -target=aws_budgets_budget.monthly"
called "railpass-staging-timetable"
called "aws iam create-service-linked-role --aws-service-name ecs.amazonaws.com"
never "codebuild start-build"
grep -qx 'keep_data          = false' "$box/site/terraform.tfvars" || fail "the first setup must be removable"
grep -qE '^release = "[a-f0-9]{40}"$' "$box/site/release.auto.tfvars" || fail "the release must be saved"
echo "A first deployment passed."

fresh
ACCOUNT=used ANSWERS=$'owner@example.com\n' try 0 up
never "create-service-linked-role"
echo "An account that already runs containers passed."

fresh
ANSWERS=$'not an address\n' try 1 up
never "terraform apply"
echo "A wrong email address stops before anything is created."

fresh
ANSWERS=$'owner@example.com\n' IMAGES=missing BUILD=FAILED try 1 up
says "The build ended as FAILED"
[ "$(grep -c '^terraform apply' "$LOG")" = 1 ] || fail "a failed build must not deploy"
echo "A failed build does not deploy."

fresh
ANSWERS=$'owner@example.com\n' IMAGES=missing MACHINES=SMALL try 0 up
called "BUILD_GENERAL1_SMALL"
called "BUILD_GENERAL1_LARGE"
fresh
ANSWERS=$'owner@example.com\n' IMAGES=missing MACHINES=none try 1 up
says "Open Service Quotas"
fresh
ANSWERS=$'owner@example.com\n' IMAGES=missing MACHINES=none REFUSAL=AccessDeniedException try 1 up
says "AccessDeniedException"
never "BUILD_GENERAL1_LARGE"
echo "A new account without build machines gets another size or clear instructions."

fresh
ANSWERS=$'owner@example.com\n' IMAGES=missing RUNS=$'p:1\tp:2' UNFINISHED=p:1 try 0 up
called "--ids p:1 --query builds[0].buildStatus"
never "start-build"
fresh
ANSWERS=$'owner@example.com\n' IMAGES=missing RUNS=$'p:1\tp:2' try 0 up
called "start-build"
echo "A build that is still running is used, not repeated."

for trouble in STABLE=no RUNNING=the-earlier-version; do
  fresh
  ANSWERS=$'owner@example.com\n'
  export "${trouble?}"
  try 1 up
  unset "${trouble%%=*}"
  says "This version did not start"
  says "second event"
  never "railpass-staging-timetable"
done
echo "A version that does not start is reported, also when AWS went back to the earlier one."

fresh
ANSWERS=$'owner@example.com\n' EXIT_CODE=1 try 1 up
says "The timetable task failed: Essential container in task exited"
says "may have no trains yet"
fresh
ANSWERS=$'owner@example.com\n' EXIT_CODE=None try 1 up
says "The timetable task failed"
fresh
ANSWERS=$'owner@example.com\n' LOST=2 try 0 up
fresh
ANSWERS=$'owner@example.com\n' LOST=99 try 1 up
says "AWS stopped answering"
fresh
ANSWERS=$'owner@example.com\n' BUSY=3 try 0 up
[ "$(grep -c "ecs describe-tasks" "$LOG")" = 4 ] || fail "should have waited for the task to stop"
echo "A failed timetable is reported."

# CloudShell loses its files, the account keeps the records.
fresh
ANSWERS=$'owner@example.com\n' try 0 up
fresh keep-records
ANSWERS='' try 0 up
never "create-bucket"
grep -q 'owner@example.com' "$box/site/terraform.tfvars" || fail "the settings must come back"
echo "A lost CloudShell gets its settings back."

for trouble in unlisted unread; do
  fresh keep-records
  ANSWERS=$'owner@example.com\n' STORAGE=$trouble try 1 up
  says "could not be read"
  never "terraform"
  [ ! -f "$box/site/terraform.tfvars" ] || fail "must not write default settings"
done
fresh keep-records
try 0 up
sed -i 's/public_site .*/public_site = false/' "$box/site/terraform.tfvars"
try 0 up
grep -q "public_site = false" "$STORE/terraform.tfvars" || fail "an edit made here must be saved"
sed -i 's/= 60/= 40/' "$STORE/terraform.tfvars"
try 1 up
says "changed somewhere else"
grep -q "= 40" "$STORE/terraform.tfvars" || fail "must not overwrite newer settings"
echo "Saved settings are never guessed or overwritten."

fresh keep-records
touch "$STORE/terraform.tfstate.tflock"
try 1 up
says "railpass.sh unlock"
never "terraform apply"
try 0 unlock
try 0 up
echo "A second deployment waits, and a lock left behind can be removed."

fresh keep-records
try 0 admin owner@example.com 0b0601a0-0000-4000-8000-000000000000
called '"command":["grant-admin","owner@example.com","0b0601a0-0000-4000-8000-000000000000"]'
fresh keep-records
try 1 admin 'a"b@example.com' 0b0601a0-0000-4000-8000-000000000000
never "ecs run-task"
echo "Administrator access checks its input."

fresh keep-records
try 0 status
says "test-site"
says "1 of 1 app copies"
says "12.34 USD"
EXISTS=part try 0 status
says "Only part of the site exists"
says "12.34 USD"
EXISTS=unread try 1 status
EXISTS=none try 0 status
says "Nothing is running"
never "terraform apply"
echo "Status tells a running, partial and removed site apart."

fresh keep-records
try 0 down
called "terraform destroy"
says "The site is removed"
fresh keep-records
REMOVED=partly try 1 down
says "charges continue"
fresh
try 1 down
says "There is no Railpass site"
never "terraform"
fresh
try 1
says "railpass.sh up"
echo "Removal and help passed."
