#!/bin/sh
# 每 5 秒記錄一次主機負載與 Docker 回應時間，供 CI 瀏覽器測試變慢時查因。
# 只記程式名稱，不記命令列參數，避免把測試憑證寫進紀錄。
while :; do
  begin=$(date +%s%3N)
  timeout 60 docker ps --all >/dev/null 2>&1
  code=$?
  echo "== $(date -u +%FT%T.%3NZ) load=$(cut -d' ' -f1-3 /proc/loadavg | tr ' ' ',') docker_ms=$(($(date +%s%3N) - begin)) docker_exit=$code"
  awk '/^(MemAvailable|SwapFree|Dirty|Writeback):/ { printf "%s%s ", $1, $2 } END { print "" }' /proc/meminfo
  for kind in cpu io memory; do
    sed "s/^/$kind /" "/proc/pressure/$kind" 2>/dev/null
  done
  # 第二次取樣才是當下的 CPU 用量；第一次是開機以來的平均。
  top -b -n 2 -d 1 -w 120 | awk '/^top -/ { round++ } round == 2 && (/^%Cpu/ || (/^ *[0-9]+ / && shown++ < 8))'
  sleep 4
done
