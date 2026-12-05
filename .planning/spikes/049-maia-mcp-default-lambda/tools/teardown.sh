#!/usr/bin/env bash
# Remove every spike-049 resource (tag spike=049).
set -uo pipefail
cd "$(dirname "$0")/.."
. tools/env.sh || exit 1
for fn in maia-spike-zip-10g maia-spike-zip-2g maia-spike-s3-2g maia-spike-s3lazy-2g maia-spike-s3lazy-1g; do
  aws lambda delete-function --function-name "$fn" "${AWSF[@]}" 2>/dev/null || true
  aws logs delete-log-group --log-group-name "/aws/lambda/$fn" "${AWSF[@]}" 2>/dev/null || true
done
aws iam delete-role-policy --role-name "$ROLE" --policy-name read-weights "${AWSF[@]}" 2>/dev/null || true
aws iam detach-role-policy --role-name "$ROLE" --policy-arn arn:aws:iam::aws:policy/service-role/AWSLambdaBasicExecutionRole "${AWSF[@]}" 2>/dev/null || true
aws iam delete-role --role-name "$ROLE" "${AWSF[@]}" 2>/dev/null || true
aws s3 rm "s3://$BUCKET" --recursive "${AWSF[@]}" --only-show-errors || true
aws s3api delete-bucket --bucket "$BUCKET" "${AWSF[@]}" 2>/dev/null || true
echo "spike-049 teardown done"
