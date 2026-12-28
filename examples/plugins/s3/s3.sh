#!/bin/sh
# s3.sh <list|view|tail|info|get|put|delete> -- <at> [<id> | <file>...] [<dir>]
#
# <at> is the place the window shows: nothing (the profiles), `profile/` (its
# buckets), `profile/bucket/` or `profile/bucket/folder/`. <id> is a row in it;
# a folder ends with a slash. Both are texts from a bucket, which others may
# write into: here they are only ever words, never read as code or as options.
set -u
ENV='(env)' # the row for the AWS_ variables, where there is no profile
MAX_PAGES=5 # of 1000 names: hdir shows 5000 rows
AWS_PAGER=
export AWS_PAGER
PATH=$PATH:/opt/homebrew/bin:/usr/local/bin

say() { # <Korean> <English>
  case ${HDIR_LANG:-en} in ko) printf '%s\n' "$1" ;; *) printf '%s\n' "$2" ;; esac
}
die() {
  say "$@" >&2
  exit 2
}

s3() {
  if [ "$profile" = "$ENV" ]; then
    aws --cli-connect-timeout 10 "$@"
  else
    aws --cli-connect-timeout 10 --profile "$profile" "$@"
  fi
}

# --- the list -------------------------------------------------------------

# Lines to JSON. Fields are parted by tabs:
#   H <url|-> <prefix>          how the names below are written
#   F <key>                     a folder
#   K <key> <bytes> <time>      an object
#   B <bucket> <time>           a bucket
#   P <place> [<name>]          a profile, or a place of one's own
#   N <text>                    the note
# The JSON comes out with its backslashes doubled and other bytes than ASCII as
# \0ooo, for `printf %b`: awk programs do not agree on how to print a byte.
to_json() {
  LC_ALL=C awk -F '\t' -v bucket="$bucket" '
    function hex(c) { return index("0123456789ABCDEF", toupper(c)) - 1 }
    function chr(n) {
      if (n == 34) return BS BS "\""
      if (n == 92) return BS BS BS BS
      if (n < 32 || n == 127) return BS BS sprintf("u%04x", n)
      if (n < 128) return sprintf("%c", n)
      return BS sprintf("0%o", n)
    }
    # as it is: only what JSON (and printf) would misread
    function plain(s,   out, i, c) {
      if (index(s, "\"") == 0 && index(s, BS) == 0) return s
      out = ""
      for (i = 1; i <= length(s); i++) {
        c = substr(s, i, 1)
        out = out (c == "\"" ? chr(34) : c == BS ? chr(92) : c)
      }
      return out
    }
    function name(s,   out, i) {
      if (!url) return plain(s)
      gsub(/\+/, " ", s)
      out = ""
      while ((i = index(s, "%")) > 0) {
        out = out plain(substr(s, 1, i - 1)) \
          chr(hex(substr(s, i + 1, 1)) * 16 + hex(substr(s, i + 2, 1)))
        s = substr(s, i + 3)
      }
      return out plain(s)
    }
    function size(n,   u) {
      if (n < 1024) return n " B"
      for (u = 1; n >= 1024 && u < 6; u++) n /= 1024
      return sprintf("%.1f %siB", n, substr("KMGTP", u - 1, 1))
    }
    function time(s) { return substr(s, 1, 10) " " substr(s, 12, 5) }
    function row(id, copy, a, b, c, shown) {
      if (shown == "") shown = id
      if (copy != "") copy = ",\"copy\":\"" copy "\""
      printf("%s{\"id\":\"%s\",\"cells\":[\"%s\",\"%s\",\"%s\",\"%s\"]%s}\n",
        sep, id, shown, a, b, c, copy)
      sep = ","
    }
    BEGIN { BS = sprintf("%c", 92); sep = ""; print "{\"rows\":[" }
    $1 == "H" { url = $2 == "url"; cut = $3 == "None" ? 0 : length($3) }
    # (the folder itself may be an object too)
    ($1 == "F" || $1 == "K") && length($2) > cut {
      copy = "s3://" bucket "/" name($2)
      id = name(substr($2, cut + 1))
      if ($1 == "F") row(id, copy, "", "", "")
      else row(id, copy, size($3), time($4), $3)
    }
    $1 == "B" { row($2 "/", "s3://" $2 "/", "", time($3), "") }
    $1 == "P" { row(plain($2), "", "", "", "", plain($3)) }
    $1 == "N" { note = plain($2) }
    END {
      if (note != "") note = ",\"note\":\"" note "\""
      print "]" note "}"
    }
  '
}

rows() {
  json=$(to_json)
  printf '%b\n' "$json"
}

# Only the lines with a name are looked at, no key is. In the first file a
# profile is `[profile x]`, `[profile "x y"]` or `[default]`, in the second `[x]`.
profiles() {
  for file in "${AWS_CONFIG_FILE:-$HOME/.aws/config}" \
    "${AWS_SHARED_CREDENTIALS_FILE:-$HOME/.aws/credentials}"; do
    [ -r "$file" ] && sed -n 's/^[[:space:]]*\[\([^]]*\)\].*$/\1/p' "$file"
    echo / # (the end of a file: no name has it)
  done | awk '
    $0 == "/" { second = 1; next }
    { gsub(/^[ \t]+|[ \t\r]+$/, "") }
    !second && $0 != "default" {
      if (!sub(/^profile[ \t]+/, "")) next
      if (!gsub(/^".*"$/, "&") && /[ \t]/) next
      gsub(/^"|"$/, "")
    }
    $0 != "" && !/[\/"\\]/ && !seen[$0]++
  '
}

list_places() {
  tab=$(printf '\t')
  names=$(profiles)
  {
    # (hdir runs this in the folder of the plugin)
    [ -r places ] && sed -e 's/[[:space:]]*$//' -e '/^#/d' -e '/^$/d' \
      -e 's,/*$,/,' -e "s/^/P$tab/" places
    if [ -n "${AWS_ACCESS_KEY_ID:-}" ] || [ -z "$names" ]; then
      printf 'P\t%s/\t%s\n' "$ENV" "$(say '환경 변수' 'environment')"
    fi
    [ -n "$names" ] && printf '%s\n' "$names" | sed -e "s/^/P$tab/" -e 's,$,/,'
    [ -n "$names" ] || printf 'N\t%s\n' \
      "$(say '~/.aws에 프로필이 없음: aws configure' 'no profile in ~/.aws: aws configure')"
  } | rows
}

list_buckets() {
  out=$(s3 s3api list-buckets --output text \
    --query 'Buckets[].[`B`, Name, CreationDate]') || exit
  printf '%s\n' "$out" | rows
}

# The names are asked for in the form of an address (`%0A` ...): a tab or a
# line break in one cannot make a row of its own.
list_folder() {
  all= token= page=0
  while :; do
    out=$(s3 s3api list-objects-v2 --bucket="$bucket" --prefix="$prefix" \
      --delimiter=/ --encoding-type=url --max-keys=1000 --no-paginate \
      ${token:+--continuation-token="$token"} --output text --query '[
        [[`H`, EncodingType || `-`, Prefix]],
        CommonPrefixes[].[`F`, Prefix],
        Contents[].[`K`, Key, Size, LastModified],
        [[`T`, NextContinuationToken]]][]') || exit
    all=$all$out'
'
    page=$((page + 1))
    token=$(printf '%s\n' "$out" | sed -n 's/^T[[:space:]]//p')
    [ -n "$token" ] && [ "$token" != None ] || break
    if [ "$page" -ge "$MAX_PAGES" ]; then
      all=$all$(printf 'N\t%s' "$(say '이름이 더 있음: 앞의 5,000개만 보임' \
        'there are more: the first 5,000 names are shown')")
      break
    fi
  done
  printf '%s\n' "$all" | rows
}

# --- the actions ----------------------------------------------------------

in_bucket() {
  [ -n "$bucket" ] || die '버킷 안에서만 됨' 'only inside a bucket'
}

# <id> is an object: $key is its key.
object() {
  in_bucket
  case $1 in
    '' | */) die '폴더에는 쓸 수 없음' 'not for a folder' ;;
  esac
  key=$prefix$1
}

# aws reads a value that begins like this from that file or address.
no_address() {
  case $1 in
    file://* | fileb://* | http://* | https://*)
      die "aws가 다르게 읽는 이름이라 쓸 수 없음" 'aws would read that name as an address'
      ;;
  esac
}

view() {
  case $1 in
    *.gz) s3 s3 cp --only-show-errors "s3://$bucket/$1" - | gzip -dc ;;
    *) s3 s3 cp --only-show-errors "s3://$bucket/$1" - ;;
  esac
}

end_of() {
  case $1 in
    *.gz) view "$1" | tail -c 262144 ;;
    # (no range fits an empty object; and what is wrong is said by the second)
    *) s3 s3api get-object --bucket="$bucket" --key="$1" --range=bytes=-262144 \
      /dev/fd/3 3>&1 >/dev/null 2>&1 || view "$1" ;;
  esac
}

get() { # <id> <dir>
  name=${1%/}
  case $name in
    '' | . | .. | */*) die '이 이름으로는 저장할 수 없음' 'cannot be saved under that name' ;;
  esac
  to=${2%/}/$name
  if [ -e "$to" ] || [ -L "$to" ]; then
    die "패널의 폴더에 이미 있음: $name" "already in the panel's folder: $name"
  fi
  case $1 in
    */) s3 s3 cp --recursive --only-show-errors "s3://$bucket/$prefix$1" "$to/" ;;
    *) s3 s3 cp --only-show-errors "s3://$bucket/$prefix$1" "$to" ;;
  esac
}

# The first name that begins with <prefix>, if any. (Of all that begin with a
# name, the name itself comes first.)
first() {
  s3 s3api list-objects-v2 --bucket="$bucket" --prefix="$1" --max-keys=1 \
    --no-paginate --output text --query 'Contents[0].Key'
}

put() { # <file>...
  for file; do
    key=$prefix${file##*/}
    no_address "$key"
    if [ -d "$file" ]; then
      found=$(first "$key/") || exit
      [ "$found" = None ] || found=$key
    elif [ -f "$file" ]; then
      found=$(first "$key") || exit
    else
      die "파일이나 폴더가 아님: ${file##*/}" "neither a file nor a folder: ${file##*/}"
    fi
    [ "$found" != "$key" ] ||
      die "버킷에 이미 있음: ${file##*/}" "already in the bucket: ${file##*/}"
  done
  for file; do
    to=s3://$bucket/$prefix${file##*/}
    if [ -d "$file" ]; then
      s3 s3 cp --recursive --no-follow-symlinks --only-show-errors "$file" "$to/" || exit
    else
      s3 s3 cp --only-show-errors "$file" "$to" || exit
    fi
  done
}

# --------------------------------------------------------------------------

command -v aws >/dev/null ||
  die 'aws 명령이 없음: https://aws.amazon.com/cli/' 'there is no aws program: https://aws.amazon.com/cli/'
verb=$1 at=$3
shift 3
profile=${at%%/*}
rest=${at#*/}
bucket=${rest%%/*}
prefix=${rest#*/}
case $bucket in
  *[!abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-]* | -*)
    die '버킷 이름이 아님' 'not the name of a bucket'
    ;;
esac
no_address "$prefix"
# Looking around says soon that a server is not there; a transfer keeps trying.
case $verb in
  list | view | tail | info) export AWS_MAX_ATTEMPTS="${AWS_MAX_ATTEMPTS:-2}" ;;
esac

case $verb in
  list)
    if [ -z "$at" ]; then
      list_places
    elif [ -z "$bucket" ]; then
      list_buckets
    else
      list_folder
    fi
    ;;
  view) object "$1" && no_address "$key" && view "$key" ;;
  tail) object "$1" && no_address "$key" && end_of "$key" ;;
  info)
    object "$1" && no_address "$key" &&
      s3 s3api head-object --bucket="$bucket" --key="$key" --output json
    ;;
  get) in_bucket && get "$1" "$2" ;;
  put) in_bucket && put "$@" ;;
  delete)
    object "$1" && no_address "$key" &&
      s3 s3api delete-object --bucket="$bucket" --key="$key" >/dev/null
    ;;
  *) die 'unknown verb' 'unknown verb' ;;
esac
