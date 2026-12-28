#!/bin/sh
# pod.sh <logs|describe|shell|delete> -- <namespace>/<name>
# The id is a row of list.sh: text from a cluster, not to be trusted. It is
# taken only when both parts can be names of Kubernetes, and it is never read
# by a shell as anything but a word.
LC_ALL=C
export LC_ALL
verb=$1
id=$3

refuse() {
  echo "not a pod id" >&2
  exit 2
}

case $id in
  */*) ;;
  *) refuse ;;
esac
ns=${id%%/*}
name=${id#*/}
for word in "$ns" "$name"; do
  case $word in
    '' | -* | *[!abcdefghijklmnopqrstuvwxyz0123456789.-]*) refuse ;;
  esac
done

case $verb in
  logs) exec kubectl logs --tail=500 -n "$ns" -- "$name" ;;
  describe) exec kubectl describe pod -n "$ns" -- "$name" ;;
  shell) exec kubectl exec -it -n "$ns" "$name" -- sh ;;
  delete) exec kubectl delete pod -n "$ns" -- "$name" ;;
  *)
    echo "unknown verb" >&2
    exit 2
    ;;
esac
