#!/usr/bin/env bash
# Redeploy the local claudash server (the "claudash" boot task from
# windows-service.sh) from a commit. It builds in its own git worktree, so
# what ships is exactly that commit, never unfinished edits in the checkout.
# Works from Git Bash or WSL.
#
#   scripts/deploy-local.sh launch <rev>   start a deploy in the background if the server is running
#                                          (what .githooks/pre-push does on a push of master)
#   scripts/deploy-local.sh run <rev>      deploy now, in the foreground
#
# A launched deploy shows on the dashboard as "deploy claudash <sha>" and
# logs to %LOCALAPPDATA%\claudash\deploy.log. Deploys queue on the exclusive
# "deploy-local" lock, so pushes in a row deploy one after another.
set -euo pipefail
# Git hands hooks GIT_DIR (relative, ".git") and friends; they'd point every
# `git -C <worktree>` below back at the wrong repository.
unset $(git rev-parse --local-env-vars)

PORT=7700
TASK=claudash
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
SELF="$REPO/scripts/deploy-local.sh"

ps() { powershell.exe -NoProfile -NonInteractive -Command "$1" | tr -d '\r'; }
if command -v wslpath >/dev/null 2>&1; then
    WSL=1
    unix() { wslpath -u "$1"; }
    win() { wslpath -w "$1"; }
else
    WSL=
    unix() { cygpath -u "$1"; }
    win() { cygpath -w "$1"; }
fi
say() { printf 'deploy-local: %s\n' "$*"; }

HOME_DIR=$(unix "$(ps '$env:LOCALAPPDATA')\claudash")
WT="$HOME_DIR/deploy-src"
LOG="$HOME_DIR/deploy.log"
CLAUDASH=$(unix "$(ps '$env:USERPROFILE')\.cargo\bin\claudash.exe")

# The boot task exists and its server answers.
running() {
    [ -x "$CLAUDASH" ] &&
        "$CLAUDASH" health --url "http://127.0.0.1:$PORT" >/dev/null 2>&1 &&
        [ -n "$(ps "(Get-ScheduledTask -TaskName '$TASK' -ErrorAction SilentlyContinue).TaskName")" ]
}

launch() {
    local sha
    sha=$(git -C "$REPO" rev-parse --verify "$1^{commit}")
    if ! running; then
        say "the local server isn't running; not redeploying"
        return 0
    fi
    mkdir -p "$HOME_DIR"
    say "redeploying ${sha:0:7} in the background (dashboard, or $(win "$LOG"))"
    # Fully detached, so it outlives the push (and this Claude session). The
    # environment, CLAUDASH_OWNER included, carries over, so the job nests
    # under whoever pushed.
    if [ -n "$WSL" ]; then
        setsid -f bash "$SELF" job "$sha" </dev/null >/dev/null 2>&1
    else
        ps "Start-Process -WindowStyle Hidden -FilePath '$(win "$(command -v bash)")' -ArgumentList '\"$(win "$SELF")\" job $sha'"
    fi
}

# The background half of launch: report to the dashboard, wait for the lock.
job() {
    local sha=$1
    exec >"$LOG" 2>&1
    "$CLAUDASH" relay run --title "deploy claudash ${sha:0:7}" \
        --goal "Rebuild and restart the local claudash server from commit ${sha:0:7}" -- \
        "$CLAUDASH" relay lock deploy-local --exclusive -- bash "$SELF" run "$sha"
}

run() {
    local sha
    sha=$(git -C "$REPO" rev-parse --verify "$1^{commit}")
    if [ ! -e "$WT/.git" ]; then
        say "creating the deploy worktree $(win "$WT")"
        git -C "$REPO" worktree add --detach "$WT" "$sha"
    fi
    git -C "$WT" checkout -q --detach --force "$sha"
    git -C "$WT" clean -q -fd
    say "deploying $(git -C "$WT" log -1 --format='%h %s')"
    "$WT/scripts/windows-service.sh" update
    say "deployed ${sha:0:7}"
}

case "${1:-}" in
launch) launch "${2:?commit}" ;;
job) job "${2:?commit}" ;;
run) run "${2:?commit}" ;;
*)
    sed -n '2,13p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
