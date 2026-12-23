#!/bin/bash
# Gives the real cron and systemd some jobs that cannot work and checks what overdue says.
# It writes to /etc and does not clean up: only for a machine that is thrown away afterwards.
set -euo pipefail
[ "${CI:-}" = true ] || { echo "only for a throwaway CI machine" >&2; exit 1; }
overdue=$1

cron() { printf '%b\n' "$2" | sudo tee "/etc/cron.d/$1" > /dev/null; }
unit() { printf '%b\n' "$2" | sudo tee "/etc/systemd/system/$1" > /dev/null; }

cron real-percent '* * * * * root echo a > /tmp/real-$(date +%F)'
cron real-fine '* * * * * root echo a > /tmp/real-fine'
cron real-path '* * * * * root real-tool'
printf '#!/bin/sh\ntrue\n' | sudo tee /usr/local/bin/real-tool > /dev/null
sudo chmod 755 /usr/local/bin/real-tool
printf '#!/bin/bash\r\ntrue\r\n' | sudo tee /usr/local/bin/real-crlf > /dev/null
sudo chmod 755 /usr/local/bin/real-crlf
cron real-crlf '* * * * * root /usr/local/bin/real-crlf'
sudo install -m 755 "$overdue" /usr/local/bin/overdue
cron real-run '* * * * * root /usr/local/bin/overdue run --name real-run -- sh -c "echo disk full; exit 3"'
cron real-good '* * * * * root /usr/local/bin/overdue run --name real-good --timeout 1m -- /usr/local/bin/real-tool'

unit real-loop.service '[Service]\nType=oneshot\nExecStart=/bin/true'
unit real-loop.timer '[Timer]\nOnUnitActiveSec=1h'
unit real-fails.service '[Service]\nType=oneshot\nExecStart=/bin/sh -c "exit 7"'
unit real-fails.timer '[Timer]\nOnActiveSec=1s\nOnCalendar=daily'
sudo systemctl daemon-reload
sudo systemctl start real-loop.timer real-fails.timer
sudo systemctl start cron

# until cron has had its next full minute
sleep 65
[ -e /tmp/real-fine ]
[ "$(ls /tmp/real-2* 2> /dev/null | wc -l)" = 0 ]

code=0
sudo "$overdue" --json > /tmp/jobs.json || code=$?
[ "$code" = 1 ]
expect() {
  jq -r --arg n "$1" '.jobs[] | select(.name == $n) | "\(.status) \(.name): \(.reasons | join("; "))"' /tmp/jobs.json | tee /tmp/line
  grep -q "^$2 .*$3" /tmp/line || { echo "expected: $2 ... $3" >&2; exit 1; }
}
expect /etc/cron.d/real-percent:1 broken 'first %'
expect /etc/cron.d/real-path:1 broken 'write /usr/local/bin/real-tool'
expect /etc/cron.d/real-crlf:1 broken 'Windows line breaks'
expect /etc/cron.d/real-fine:1 ran 'last started'
expect '/etc/cron.d/real-run:1 (real-run)' failing 'exit code 3.*disk full'
expect '/etc/cron.d/real-good:1 (real-good)' ok ''
expect real-loop.timer broken 'never fired'
expect real-fails.timer failing 'exit code 7'
