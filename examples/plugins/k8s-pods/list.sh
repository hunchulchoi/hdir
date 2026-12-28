#!/bin/sh
# One row per pod, parted by tabs: <namespace>/<name>, phase, node.
# The first field is the row's id and its first column.
out=$(kubectl get pods --all-namespaces --no-headers \
  -o custom-columns=NS:.metadata.namespace,NAME:.metadata.name,PHASE:.status.phase,NODE:.spec.nodeName) || exit
[ -n "$out" ] || exit 0
printf '%s\n' "$out" | awk '{ printf "%s/%s\t%s\t%s\n", $1, $2, $3, $4 }'
