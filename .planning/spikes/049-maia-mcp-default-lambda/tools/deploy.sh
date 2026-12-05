#!/usr/bin/env bash
# Deploy spike-049 functions. Usage: tools/deploy.sh <scratch dir holding code-only.zip and with-models.zip>
set -euo pipefail
cd "$(dirname "$0")/.."
. tools/env.sh || exit 1
P="$1"
aws s3api head-bucket --bucket "$BUCKET" "${AWSF[@]}" 2>/dev/null || {
  aws s3api create-bucket --bucket "$BUCKET" "${AWSF[@]}" >/dev/null
  aws s3api put-bucket-tagging --bucket "$BUCKET" --tagging 'TagSet=[{Key=spike,Value=049},{Key=project,Value=maia-chess-coach}]' "${AWSF[@]}"
  aws s3api put-public-access-block --bucket "$BUCKET" --public-access-block-configuration BlockPublicAcls=true,IgnorePublicAcls=true,BlockPublicPolicy=true,RestrictPublicBuckets=true "${AWSF[@]}"
}
aws s3 cp "$P/with-models.zip" "s3://$BUCKET/pkg/with-models.zip" "${AWSF[@]}" --only-show-errors
aws s3 cp "$P/code-only.zip" "s3://$BUCKET/pkg/code-only.zip" "${AWSF[@]}" --only-show-errors
for f in maia2-rapid.safetensors maia2-blitz.safetensors; do
  aws s3 cp "$P/pkg/models/$f" "s3://$BUCKET/weights/$f" "${AWSF[@]}" --only-show-errors
done
if ! aws iam get-role --role-name "$ROLE" "${AWSF[@]}" >/dev/null 2>&1; then
  aws iam create-role --role-name "$ROLE" --tags Key=spike,Value=049 Key=project,Value=maia-chess-coach "${AWSF[@]}" \
    --assume-role-policy-document '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Principal":{"Service":"lambda.amazonaws.com"},"Action":"sts:AssumeRole"}]}' >/dev/null
  aws iam attach-role-policy --role-name "$ROLE" --policy-arn arn:aws:iam::aws:policy/service-role/AWSLambdaBasicExecutionRole "${AWSF[@]}"
  aws iam put-role-policy --role-name "$ROLE" --policy-name read-weights "${AWSF[@]}" \
    --policy-document "{\"Version\":\"2012-10-17\",\"Statement\":[{\"Effect\":\"Allow\",\"Action\":\"s3:GetObject\",\"Resource\":\"arn:aws:s3:::$BUCKET/weights/*\"}]}"
  sleep 10  # IAM propagation before Lambda can assume the role
fi
ROLE_ARN="arn:aws:iam::$ACCOUNT:role/$ROLE"
mk() { # name memory zip env
  local name=$1 mem=$2 key=$3 env=$4
  if aws lambda get-function --function-name "$name" "${AWSF[@]}" >/dev/null 2>&1; then
    aws lambda update-function-code --function-name "$name" --s3-bucket "$BUCKET" --s3-key "$key" "${AWSF[@]}" >/dev/null
  else
    aws lambda create-function --function-name "$name" --runtime provided.al2023 --architectures arm64 --handler bootstrap \
      --role "$ROLE_ARN" --memory-size "$mem" --timeout 120 --ephemeral-storage Size=1024 \
      --code "S3Bucket=$BUCKET,S3Key=$key" --environment "Variables={$env,PLATFORM=lambda-$mem}" --tags "$TAGS" "${AWSF[@]}" >/dev/null
  fi
  aws lambda wait function-active-v2 --function-name "$name" "${AWSF[@]}"
  echo "deployed $name"
}
mk maia-spike-zip-10g 10240 pkg/with-models.zip "MAIA_DIR=/var/task/models"
mk maia-spike-zip-2g 2048 pkg/with-models.zip "MAIA_DIR=/var/task/models"
mk maia-spike-s3-2g 2048 pkg/code-only.zip "MAIA_S3=s3://$BUCKET/weights"
mk maia-spike-s3lazy-2g 2048 pkg/code-only.zip "MAIA_S3=s3://$BUCKET/weights,LAZY_MODELS=1"
mk maia-spike-s3lazy-1g 1024 pkg/code-only.zip "MAIA_S3=s3://$BUCKET/weights,LAZY_MODELS=1"
