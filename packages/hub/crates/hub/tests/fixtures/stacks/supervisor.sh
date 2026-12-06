#!/bin/sh
# Acme umbrella supervisor: builds the API, then runs the API and frontend together.
set -e
rustc -O --edition 2021 api/server.rs -o "$HUB_CACHE_DIR/acme-api"
"$HUB_CACHE_DIR/acme-api" &
php -S "127.0.0.1:$WEB_PORT" -t web &
wait
