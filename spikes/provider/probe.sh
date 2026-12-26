#!/usr/bin/env bash
# Nebius Token Factory capability probe for spike #2 (see docs/spikes/provider.md).
#
#   spikes/provider/probe.sh                  # live run: catalogue + 2 models, ~13 calls
#   spikes/provider/probe.sh MODEL [MODEL..]  # live run on the models you name
#   spikes/provider/probe.sh --dry-run        # print request bodies; no Keychain, no network
#   --only CHECKS   comma list of: tools,roundtrip,json_schema,image,image+schema,stream
#                   (roundtrip also runs tools, which it needs). Cheap reruns.
#   --no-think      add chat_template_kwargs.enable_thinking=false to the json_schema,
#                   image and image+schema calls (Qwen-style switch; not documented by
#                   Nebius, so this flag is how we find out whether it is honoured)
#
# This is a manual spike tool. It is NOT a cargo test and must never run in CI:
# every live run costs money (a few cents) and needs the owner's key.
#
# The API key is read from macOS Keychain into a shell variable that is NOT exported.
# It reaches curl through a --config file on a process substitution, so it never shows
# up in argv (`ps`), in files, or in this script's output. Never add `set -x` or `curl -v`.
#
# Output is PASS/FAIL lines plus short snippets of model output about the synthetic P60.
# It holds no key and no personal data, so it is safe to paste into the PR.

# `bash -x probe.sh` (or SHELLOPTS=xtrace) would print the key in the trace. Refuse to run
# rather than silently fix it, so whoever tried to debug this way knows why.
case "$-" in
  *x*)
    echo "probe.sh: refusing to run with xtrace (bash -x / set -x): it would print the API key." >&2
    exit 1
    ;;
esac

set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
# A probe-specific name: a generic BASE_URL exported by another project must never
# receive the key.
BASE_URL="${AIDM_PROBE_BASE_URL:-https://api.tokenfactory.nebius.com/v1}"
KEYCHAIN_SERVICE="${AIDM_KEYCHAIN_SERVICE:-aidm-nebius}"
SCHEMA_FILE="$HERE/classification.schema.json"
IMAGE_FILE="$HERE/sample-p60.png"

# Default candidate. It comes from a third-party catalogue snapshot (Dec 2026) and is
# UNVERIFIED: the catalogue step below checks it exists. With no model arguments the probe
# also adds the cheapest other image-capable model from the live catalogue, so we look
# at what Nebius actually serves instead of trusting our list.
DEFAULT_MODELS="Qwen/Qwen3.8-27B"
AUTO_EXTRA_MODELS=1

ALL_CHECKS="tools,roundtrip,json_schema,image,image+schema,stream"
DRY_RUN=0
NO_THINK=0
ONLY=""
MODELS=""
while [ $# -gt 0 ]; do
  case "$1" in
    --dry-run) DRY_RUN=1 ;;
    --no-think) NO_THINK=1 ;;
    --only)
      [ $# -ge 2 ] || {
        echo "--only needs a list, e.g. --only json_schema,image" >&2
        exit 2
      }
      ONLY="$2"
      shift
      ;;
    --only=*) ONLY="${1#--only=}" ;;
    -h | --help)
      sed -n '2,22p' "$0"
      exit 0
      ;;
    -*)
      echo "unknown flag: $1" >&2
      exit 2
      ;;
    *) MODELS="$MODELS $1" ;;
  esac
  shift
done
# Reject typos in --only, so a misspelt check never silently runs nothing.
for c in $(echo "$ONLY" | tr ',' ' '); do
  case ",$ALL_CHECKS," in
    *",$c,"*) ;;
    *)
      echo "unknown check in --only: $c (choose from $ALL_CHECKS)" >&2
      exit 2
      ;;
  esac
done

# want CHECK: true if this check should run (all of them when --only is not given).
want() {
  [ -z "$ONLY" ] && return 0
  case ",$ONLY," in *",$1,"*) return 0 ;; esac
  return 1
}
AUTO_PICK=0
if [ -z "$MODELS" ]; then
  MODELS="$DEFAULT_MODELS"
  AUTO_PICK=1
fi

# The key goes to BASE_URL, so only allow https. Plain http is allowed for a loopback
# host only, so the probe can be tested against a local mock server.
case "$BASE_URL" in
  # No '@' at all: in http://localhost:80@evil.example/ everything before '@' is userinfo,
  # so the real host is evil.example and the loopback exception below would be bypassed.
  *@*)
    echo "AIDM_PROBE_BASE_URL must not contain '@': $BASE_URL" >&2
    exit 2
    ;;
  https://*) ;;
  http://127.0.0.1:* | http://127.0.0.1/* | http://localhost:* | http://localhost/*) ;;
  *)
    echo "AIDM_PROBE_BASE_URL must start with https:// (http only for 127.0.0.1/localhost): $BASE_URL" >&2
    exit 2
    ;;
esac

for tool in curl jq base64; do
  command -v "$tool" >/dev/null || {
    echo "missing tool: $tool" >&2
    exit 1
  }
done

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

NEBIUS_API_KEY=""
if [ "$DRY_RUN" -eq 0 ]; then
  if ! NEBIUS_API_KEY="$(/usr/bin/security find-generic-password -s "$KEYCHAIN_SERVICE" -w 2>/dev/null)"; then
    echo "Couldn't read '$KEYCHAIN_SERVICE' from Keychain. If it is there, run this again and click" >&2
    echo "  Allow (not Always Allow). If not, add it in Keychain Access: follow the steps under" >&2
    echo "  Braintrust > Keys in evals/README.md, with the name $KEYCHAIN_SERVICE." >&2
    exit 1
  fi
  # The interactive `security ... -w` prompt silently cuts input at about 128 characters,
  # and Nebius keys are longer, so a short stored key means a truncated one (it shows up
  # as HTTP 401). Only the length is printed, never the key.
  if [ "${#NEBIUS_API_KEY}" -le 128 ]; then
    echo "WARNING: the Keychain key is only ${#NEBIUS_API_KEY} characters; it was probably truncated" >&2
    echo "  by the interactive prompt. Re-store it from the clipboard (see spikes/provider/README.md)." >&2
  fi
fi

TOTAL_CALLS=0
CODE=""
TTFB=""
# Catalogue prices are $ per token as strings; show them as $ per 1M tokens, 2 decimals.
JQ_PER_M='def per_m: ((. // "0") | tonumber * 1e8 | round / 100); '

# api METHOD PATH OUT_FILE [BODY_FILE]
# Sets CODE (HTTP status, 000 on network error) and TTFB (seconds to first byte).
# Runs in the current shell (not a $(...) subshell) so TOTAL_CALLS keeps counting.
# In dry-run mode it prints the request instead of sending it.
api() {
  local method="$1" path="$2" out="$3" body="${4:-}"
  if [ "$DRY_RUN" -eq 1 ]; then
    echo "  [dry-run] $method $BASE_URL$path" >&2
    if [ -n "$body" ]; then
      # Shorten the base64 image so the dry-run output stays readable.
      jq '(.. | .url? | strings | select(startswith("data:"))) |= .[0:40] + "...(truncated)"' "$body" >&2
    fi
    CODE="000"
    TTFB="0"
    return
  fi
  TOTAL_CALLS=$((TOTAL_CALLS + 1))
  local extra=()
  if [ -n "$body" ]; then
    extra=(-H "Content-Type: application/json" --data-binary "@$body")
  fi
  local status
  # printf is a shell builtin, so the key is not passed on any command line.
  # ${extra[@]+...} keeps bash 3.2 (macOS) happy with an empty array under set -u.
  # -q must be the FIRST argument: it stops curl reading ~/.curlrc, which could add
  # tracing, verbose output or a proxy and so leak the Authorization header.
  status="$(curl -q -sS -X "$method" -o "$out" -w '%{http_code} %{time_starttransfer}' \
    --max-time 90 \
    --config <(printf 'header = "Authorization: Bearer %s"\n' "$NEBIUS_API_KEY") \
    ${extra[@]+"${extra[@]}"} "$BASE_URL$path" 2>/dev/null)" || status="000 0"
  CODE="${status%% *}"
  TTFB="${status#* }"
  [ -s "$out" ] || echo '{}' >"$out"
}

# One line per check. Short so the owner can paste the whole run.
result() { printf '  %-5s %-22s %s\n' "$1" "$2" "$3"; }

# Tokens, finish reason and whether hidden reasoning was produced (Qwen3-style models
# may "think" by default, which burns tokens and can truncate JSON).
meta() {
  jq -r '"usage in=\(.usage.prompt_tokens // "MISSING") out=\(.usage.completion_tokens // "MISSING")"
    + " finish=\(.choices[0].finish_reason // "?")"
    + (if (.choices[0].message.reasoning_content // .choices[0].message.reasoning // "") != ""
       then " reasoning=yes" else "" end)' "$1" 2>/dev/null || echo "unparseable response"
}

# Short, sanitised error message for FAIL lines. The output gets pasted into a PR, and
# some servers echo part of the key in auth errors, so:
#  - 401/403: fixed text, the body is never shown;
#  - otherwise only the JSON error message (never a raw body), with the key and anything
#    key-like redacted, on one line, cut to 120 characters.
# Uses CODE from the api call just made.
error_snippet() {
  if [ "$CODE" = "401" ] || [ "$CODE" = "403" ]; then
    echo "auth failed (check the Keychain item)"
    return
  fi
  local msg
  msg="$(jq -r '(.error.message // .error // .detail // .message // "") | tostring' "$1" 2>/dev/null || true)"
  [ -n "$msg" ] || msg="(no JSON error message)"
  if [ -n "$NEBIUS_API_KEY" ]; then
    msg="${msg//"$NEBIUS_API_KEY"/[redacted]}"
  fi
  printf '%s' "$msg" | tr '\n\r\t' '   ' |
    sed -E 's/(Bearer |sk-)[^ ]*/\1[redacted]/g; s/[A-Za-z0-9_*.=+-]{32,}/[redacted]/g' |
    cut -c1-120
}

add_usage() {
  # Keep a running token total per model so we can estimate the cost of the run.
  local in out
  in="$(jq -r '.usage.prompt_tokens // 0' "$1" 2>/dev/null || echo 0)"
  out="$(jq -r '.usage.completion_tokens // 0' "$1" 2>/dev/null || echo 0)"
  MODEL_IN=$((MODEL_IN + in))
  MODEL_OUT=$((MODEL_OUT + out))
}

# Checks the content against the §7.3 contract: every key present, no extra keys,
# doc_type from the enum, confidence a number in 0..1. "It returned JSON" is not a pass.
classification_check() {
  jq -r --slurpfile s "$SCHEMA_FILE" '
    .choices[0].message.content as $c
    | ($s[0].schema) as $sch
    | (try ($c | fromjson) catch null) as $j
    | if $j == null then "FAIL not JSON: \(($c // "") | gsub("\n"; " ") | .[0:120])"
      elif ($j | type) != "object" then "FAIL not an object"
      elif ([$j | keys[]] | sort) != ($sch.required | sort) then "FAIL keys: \([$j | keys[]] | join(","))"
      elif ($sch.properties.doc_type.enum | any(.[]; . == $j.doc_type)) | not then "FAIL doc_type=\($j.doc_type)"
      elif ($j.confidence | type) != "number" or $j.confidence < 0 or $j.confidence > 1 then "FAIL confidence=\($j.confidence)"
      else "PASS doc_type=\($j.doc_type) conf=\($j.confidence) issuer=\($j.issuer) period_end=\($j.period_end)"
      end' "$1" 2>/dev/null || echo "FAIL unparseable response"
}

# --- request bodies ----------------------------------------------------------------------

SYSTEM_CLASSIFY="You classify personal admin documents. Reply only with JSON that matches the schema. Dates are YYYY-MM-DD; use null when a field does not apply."
P60_TEXT="SYNTHETIC - NOT A REAL DOCUMENT. HMRC. P60 End of Year Certificate. Tax year 2024 to 2025 (6 April 2024 to 5 April 2025). Employee: Alex Example. Employer: Example Ltd. Pay in this employment 31,250.00. Tax deducted 3,744.00. Date issued 20 May 2025."
DESCRIBE_PROMPT="Describe this document in one sentence."
IMAGE_URI="data:image/png;base64,$(base64 <"$IMAGE_FILE" | tr -d '\n')"

# The four planner tools from spec §7.4.
TOOLS_JSON='[
  {"type":"function","function":{"name":"search_index","description":"Find indexed documents.",
    "parameters":{"type":"object","properties":{
      "doc_types":{"type":"array","items":{"type":"string"}},
      "text":{"type":"string"},
      "date_range":{"type":"object","properties":{"from":{"type":"string"},"to":{"type":"string"}}},
      "person":{"type":"string"}}}}},
  {"type":"function","function":{"name":"get_document","description":"Get fields and a text excerpt for one document.",
    "parameters":{"type":"object","properties":{"id":{"type":"string"}},"required":["id"]}}},
  {"type":"function","function":{"name":"check_rules","description":"Run the deterministic rule check for a document against a pack requirement.",
    "parameters":{"type":"object","properties":{"doc_id":{"type":"string"},"requirement_id":{"type":"string"}},"required":["doc_id","requirement_id"]}}},
  {"type":"function","function":{"name":"propose_plan","description":"Propose the final pack. Ends the loop.",
    "parameters":{"type":"object","properties":{"items":{"type":"array","items":{"type":"object","properties":{
      "requirement_id":{"type":"string"},"doc_id":{"type":"string"},"rationale":{"type":"string"}},"required":["requirement_id","doc_id"]}}},"required":["items"]}}}
]'
TOOLS_USER="Build the UK visa pack. Requirement p60_latest needs the latest P60 for Alex Example. Use the tools to find it."

# Output budgets. Thinking models (Qwen3.x) spend hundreds of tokens reasoning before
# they answer; run 1 hit finish=length at 800 / 200. These are caps, not targets:
# a model that answers early pays only for what it uses (Qwen worst case ~1 US cent/call).
MAX_TOKENS_SCHEMA=4000
MAX_TOKENS_IMAGE=2000

# Adds the thinking switch to a request body when --no-think was given.
no_think_filter='if $nothink == 1 then . + {chat_template_kwargs: {enable_thinking: false}} else . end'

build_bodies() {
  local m="$1" dir="$2"
  jq -n --arg m "$m" --argjson tools "$TOOLS_JSON" --arg u "$TOOLS_USER" '{
    model: $m, max_tokens: 600, temperature: 0, tool_choice: "auto", tools: $tools,
    messages: [{role: "system", content: "You assemble document packs. Always use the tools."},
               {role: "user", content: $u}]}' >"$dir/tools.json"

  jq -n --arg m "$m" --slurpfile s "$SCHEMA_FILE" --arg sys "$SYSTEM_CLASSIFY" --arg doc "$P60_TEXT" \
    --argjson max "$MAX_TOKENS_SCHEMA" --argjson nothink "$NO_THINK" '{
    model: $m, max_tokens: $max, temperature: 0,
    response_format: {type: "json_schema", json_schema: $s[0]},
    messages: [{role: "system", content: $sys}, {role: "user", content: ("Document text:\n" + $doc)}]}
    | '"$no_think_filter" >"$dir/schema.json"

  jq -n --arg m "$m" --arg img "$IMAGE_URI" --arg p "$DESCRIBE_PROMPT" \
    --argjson max "$MAX_TOKENS_IMAGE" --argjson nothink "$NO_THINK" '{
    model: $m, max_tokens: $max, temperature: 0,
    messages: [{role: "user", content: [{type: "text", text: $p}, {type: "image_url", image_url: {url: $img}}]}]}
    | '"$no_think_filter" >"$dir/image.json"

  # Real usage: the vision role classifies a scan straight into the §7.3 schema.
  jq -n --arg m "$m" --arg img "$IMAGE_URI" --slurpfile s "$SCHEMA_FILE" --arg sys "$SYSTEM_CLASSIFY" \
    --argjson max "$MAX_TOKENS_SCHEMA" --argjson nothink "$NO_THINK" '{
    model: $m, max_tokens: $max, temperature: 0,
    response_format: {type: "json_schema", json_schema: $s[0]},
    messages: [{role: "system", content: $sys},
               {role: "user", content: [{type: "text", text: "Classify this scanned document."},
                                        {type: "image_url", image_url: {url: $img}}]}]}
    | '"$no_think_filter" >"$dir/image_schema.json"

  # Same text as the image prompt but without the image, so the prompt-token difference
  # shows roughly how many tokens one image costs (docs do not state image pricing).
  jq -n --arg m "$m" --arg p "$DESCRIBE_PROMPT" '{
    model: $m, max_tokens: 60, temperature: 0, stream: true, stream_options: {include_usage: true},
    messages: [{role: "user", content: $p}]}' >"$dir/stream.json"
}

# Second turn of the agent loop: send tool results back and expect the model to carry on.
# The API requires an answer for EVERY tool call in the assistant message (models such
# as MiniMax return several at once; run 1 answered only the first and got HTTP 400).
# Answers are canned and synthetic, chosen by tool name.
build_roundtrip() {
  local tools_body="$1" tools_resp="$2" out="$3"
  jq -n --slurpfile b "$tools_body" --slurpfile r "$tools_resp" '
    ($r[0].choices[0].message) as $msg
    | def answer(name):
        if name == "search_index" then {candidates: [{id: "doc-17", doc_type: "p60", period_end: "2025-04-05", person: "Alex Example"}]}
        elif name == "get_document" then {id: "doc-17", doc_type: "p60", issuer: "Example Ltd", period_end: "2025-04-05", excerpt: "SYNTHETIC P60 End of Year Certificate"}
        elif name == "check_rules" then {passed: true, checks: []}
        else {ok: true} end;
      [$msg.tool_calls[] | {role: "tool", tool_call_id: .id, name: .function.name,
                            content: (answer(.function.name) | tojson)}] as $answers
    | $b[0] + {messages: ($b[0].messages + [$msg] + $answers)}
  ' >"$out"
}

# --- step 0: catalogue -------------------------------------------------------------------

echo "== Nebius probe  base=$BASE_URL  $(date -u +%Y-%m-%dT%H:%MZ)"
echo
echo "== Catalogue: image-in, text-out models (\$ per 1M tokens; image = \$ per image if set)"
CATALOGUE="$WORK/models.json"
api GET "/models?verbose=true" "$CATALOGUE"
HAVE_CATALOGUE=0
if [ "$CODE" = "200" ]; then
  HAVE_CATALOGUE=1
  jq -r "$JQ_PER_M"'.data[]
    | select((.architecture.modality // "") | split("->") | (.[0] | test("image")) and .[1] == "text")
    | "  \(.id)  ctx=\(.context_length // "?")  in=\(.pricing.prompt | per_m)  out=\(.pricing.completion | per_m)  image=\(.pricing.image // "-")  modality=\(.architecture.modality)"' \
    "$CATALOGUE" | sort
  echo "  ($(jq '.data | length' "$CATALOGUE") models in total)"
  if [ "$AUTO_PICK" -eq 1 ]; then
    extra="$(jq -r --arg skip "$MODELS" '[.data[]
        | select((.architecture.modality // "") | split("->") | (.[0] | test("image")) and .[1] == "text")
        | select((try (.pricing.prompt | tonumber) catch 0) > 0)
        | select(.id as $id | $skip | split(" ") | any(.[]; . == $id) | not)]
      | sort_by(.pricing.prompt | tonumber) | .[].id' "$CATALOGUE" | head -n "$AUTO_EXTRA_MODELS" | tr '\n' ' ')"
    MODELS="$MODELS $extra"
  fi
elif [ "$DRY_RUN" -eq 0 ]; then
  echo "  FAIL catalogue http=$CODE: $(error_snippet "$CATALOGUE")"
fi

# --- per-model checks ----------------------------------------------------------------------

SUMMARY=""
for model in $MODELS; do
  echo
  echo "== $model"
  if [ "$HAVE_CATALOGUE" -eq 1 ] && ! jq -e --arg id "$model" '.data | any(.id == $id)' "$CATALOGUE" >/dev/null; then
    result SKIP catalogue "not in the live catalogue"
    SUMMARY="$SUMMARY\n$model: not in catalogue"
    continue
  fi
  if [ "$HAVE_CATALOGUE" -eq 1 ]; then
    jq -r --arg id "$model" "$JQ_PER_M"'.data[] | select(.id == $id)
      | "  price  in=$\(.pricing.prompt | per_m)/1M  out=$\(.pricing.completion | per_m)/1M  image=\(.pricing.image // "-")  modality=\(.architecture.modality // "?")  quant=\(.quantization // "?")"' "$CATALOGUE"
  fi

  dir="$WORK/$(echo "$model" | tr '/' '_')"
  mkdir -p "$dir"
  build_bodies "$model" "$dir"
  MODEL_IN=0
  MODEL_IMAGES=0
  MODEL_OUT=0
  row=""

  # 1. tool calling (also needed by the round trip)
  verdict="skip"
  if want tools || want roundtrip; then
    api POST /chat/completions "$dir/tools.out" "$dir/tools.json"
    if [ "$DRY_RUN" -eq 1 ]; then
      verdict="DRY"
    elif [ "$CODE" != "200" ]; then
      verdict="FAIL"
      result FAIL tools "http=$CODE $(error_snippet "$dir/tools.out")"
    else
      add_usage "$dir/tools.out"
      detail="$(jq -r '.choices[0].message.tool_calls[0] // empty
        | "\(.function.name)(\(.function.arguments | .[0:100]))"
        + (if (try (.function.arguments | fromjson | type) catch "bad") == "object" then "" else "  ARGS NOT JSON" end)' "$dir/tools.out")"
      if [ -n "$detail" ] && ! echo "$detail" | grep -q "ARGS NOT JSON"; then verdict="PASS"; else verdict="FAIL"; fi
      result "$verdict" tools "${detail:-no tool_calls; content: $(jq -r '.choices[0].message.content // "" | .[0:80]' "$dir/tools.out")}  $(meta "$dir/tools.out")"
    fi
  fi
  row="$row tools=$verdict"

  # 1b. tool round trip (only if the first call produced a tool call)
  if ! want roundtrip; then
    verdict="skip"
  elif [ "$verdict" = "PASS" ]; then
    build_roundtrip "$dir/tools.json" "$dir/tools.out" "$dir/roundtrip.json"
    api POST /chat/completions "$dir/roundtrip.out" "$dir/roundtrip.json"
    if [ "$CODE" != "200" ]; then
      verdict="FAIL"
      result FAIL tool-roundtrip "http=$CODE $(error_snippet "$dir/roundtrip.out")"
    else
      add_usage "$dir/roundtrip.out"
      verdict="PASS"
      result PASS tool-roundtrip "answered $(jq '[.messages[] | select(.role == "tool")] | length' "$dir/roundtrip.json") call(s); $(jq -r '.choices[0].message | if .tool_calls then "next call: \(.tool_calls[0].function.name)" else "text: \(.content // "" | .[0:80])" end' "$dir/roundtrip.out")  $(meta "$dir/roundtrip.out")"
    fi
  elif [ "$DRY_RUN" -eq 1 ]; then
    verdict="DRY"
  else
    verdict="n/a"
  fi
  row="$row roundtrip=$verdict"

  # 2. json_schema structured output (text in)
  verdict="skip"
  if want json_schema; then
    api POST /chat/completions "$dir/schema.out" "$dir/schema.json"
    if [ "$DRY_RUN" -eq 1 ]; then
      verdict="DRY"
    elif [ "$CODE" != "200" ]; then
      verdict="FAIL"
      result FAIL json_schema "http=$CODE $(error_snippet "$dir/schema.out")"
    else
      add_usage "$dir/schema.out"
      check="$(classification_check "$dir/schema.out")"
      verdict="${check%% *}"
      result "$verdict" json_schema "${check#* }  $(meta "$dir/schema.out")"
    fi
  fi
  row="$row json_schema=$verdict"

  # 3. image input (base64 data URI; the docs do not confirm data URIs, this tests it)
  image_prompt_tokens=""
  verdict="skip"
  if want image; then
    api POST /chat/completions "$dir/image.out" "$dir/image.json"
    if [ "$DRY_RUN" -eq 1 ]; then
      verdict="DRY"
    elif [ "$CODE" != "200" ]; then
      verdict="FAIL"
      result FAIL image "http=$CODE $(error_snippet "$dir/image.out")"
    else
      add_usage "$dir/image.out"
      MODEL_IMAGES=$((MODEL_IMAGES + 1))
      image_prompt_tokens="$(jq -r '.usage.prompt_tokens // empty' "$dir/image.out")"
      text="$(jq -r '.choices[0].message.content // ""' "$dir/image.out")"
      # The picture says P60 in large letters; a model that really saw it should say so.
      if echo "$text" | grep -qi "p60"; then verdict="PASS"; else verdict="FAIL"; fi
      result "$verdict" image "\"$(echo "$text" | tr '\n' ' ' | head -c 100)\"  $(meta "$dir/image.out")"
    fi
  fi
  row="$row image=$verdict"

  # 4. image + json_schema together (what the vision role really does)
  verdict="skip"
  if want image+schema; then
    api POST /chat/completions "$dir/image_schema.out" "$dir/image_schema.json"
    if [ "$DRY_RUN" -eq 1 ]; then
      verdict="DRY"
    elif [ "$CODE" != "200" ]; then
      verdict="FAIL"
      result FAIL image+json_schema "http=$CODE $(error_snippet "$dir/image_schema.out")"
    else
      add_usage "$dir/image_schema.out"
      MODEL_IMAGES=$((MODEL_IMAGES + 1))
      check="$(classification_check "$dir/image_schema.out")"
      verdict="${check%% *}"
      result "$verdict" image+json_schema "${check#* }  $(meta "$dir/image_schema.out")"
    fi
  fi
  row="$row image+schema=$verdict"

  # 5. streaming with usage in the last chunk; time to first byte as a TTFT proxy
  verdict="skip"
  if want stream; then
    api POST /chat/completions "$dir/stream.out" "$dir/stream.json"
    if [ "$DRY_RUN" -eq 1 ]; then
      verdict="DRY"
    elif [ "$CODE" != "200" ]; then
      verdict="FAIL"
      result FAIL stream "http=$CODE $(error_snippet "$dir/stream.out")"
    else
      # Server-sent events: keep the JSON after "data: ", drop the [DONE] marker.
      sed -n 's/^data: //p' "$dir/stream.out" | grep -v '^\[DONE\]' >"$dir/chunks.jsonl" || true
      chunks="$(wc -l <"$dir/chunks.jsonl" | tr -d ' ')"
      tail -n 1 "$dir/chunks.jsonl" >"$dir/last_chunk.json"
      base_prompt_tokens="$(jq -r '.usage.prompt_tokens // empty' "$dir/last_chunk.json" 2>/dev/null || true)"
      if [ -n "$base_prompt_tokens" ]; then
        verdict="PASS"
        add_usage "$dir/last_chunk.json"
        result PASS stream "chunks=$chunks ttfb=${TTFB}s usage in=$base_prompt_tokens out=$(jq -r '.usage.completion_tokens' "$dir/last_chunk.json")"
      else
        verdict="FAIL"
        result FAIL stream "chunks=$chunks ttfb=${TTFB}s no usage in last chunk"
      fi
      if [ -n "$image_prompt_tokens" ] && [ -n "$base_prompt_tokens" ]; then
        result INFO image-tokens "~$((image_prompt_tokens - base_prompt_tokens)) prompt tokens for one ${IMAGE_FILE##*/} (642x378)"
      fi
    fi
  fi
  row="$row stream_usage=$verdict"

  if [ "$DRY_RUN" -eq 0 ] && [ "$HAVE_CATALOGUE" -eq 1 ]; then
    # Images billed per image (pricing.image non-zero) are added on top of tokens.
    cost="$(jq -r --arg id "$model" --argjson i "$MODEL_IN" --argjson o "$MODEL_OUT" --argjson n "$MODEL_IMAGES" '.data[] | select(.id == $id)
      | def num: (try tonumber catch 0);
        ($i * (.pricing.prompt // "0" | num) + $o * (.pricing.completion // "0" | num) + $n * (.pricing.image // "0" | num))
      | . * 10000 | round / 10000' "$CATALOGUE")"
    result INFO run-cost "tokens in=$MODEL_IN out=$MODEL_OUT images=$MODEL_IMAGES  ~\$$cost (incl. per-image price if set)"
  fi
  SUMMARY="$SUMMARY\n$model:$row"
done

echo
echo "== Summary ($TOTAL_CALLS live calls)"
printf "%b\n" "$SUMMARY" | sed '/^$/d; s/^/  /'
