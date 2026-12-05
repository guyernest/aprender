# Spike 049 target: the dev/test environment. Sourced; fails by return status (option-neutral).
EXPECT_PROFILE=ze-kasher-dev
EXPECT_REGION=us-east-1
if [ -n "${AWS_PROFILE:-}" ] && [ "$AWS_PROFILE" != "$EXPECT_PROFILE" ]; then
  echo "refusing: assumed AWS_PROFILE=$AWS_PROFILE but spike 049 targets $EXPECT_PROFILE" >&2; return 1
fi
for v in AWS_REGION AWS_DEFAULT_REGION; do
  eval "val=\${$v:-}"
  if [ -n "$val" ] && [ "$val" != "$EXPECT_REGION" ]; then
    echo "refusing: assumed $v=$val but spike 049 targets $EXPECT_REGION" >&2; return 1
  fi
done
AWSF=(--profile "$EXPECT_PROFILE" --region "$EXPECT_REGION")
ACCOUNT=$(aws sts get-caller-identity "${AWSF[@]}" --query Account --output text) || return 1
BUCKET="maia-spike-049-$ACCOUNT"
ROLE=maia-spike-049-lambda
TAGS="spike=049,project=maia-chess-coach"
