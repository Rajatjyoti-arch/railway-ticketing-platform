# shellcheck shell=bash
# Runs inside the AWS build machine. build.tf supplies the variables.
set -euo pipefail
[[ $RELEASE =~ ^[a-f0-9]{40}$ ]] || { echo "RELEASE must be a full commit"; exit 1; }
git init -q source
cd source
git fetch -q --depth 1 "$SOURCE" "$RELEASE"
git checkout -q FETCH_HEAD
aws ecr get-login-password | docker login --username AWS --password-stdin "${REPOSITORY%/*}"
for image in timetable app; do
  tag="$image-$RELEASE"
  if aws ecr describe-images --repository-name "$NAME" --image-ids "imageTag=$tag" >/dev/null 2>&1; then
    echo "$tag is already built"
    continue
  fi
  target=()
  [ "$image" = app ] || target=(--target "$image")
  docker build --platform linux/amd64 --build-arg REGISTRY=public.ecr.aws/docker/library "${target[@]}" -t "$REPOSITORY:$tag" .
  docker push "$REPOSITORY:$tag"
done
