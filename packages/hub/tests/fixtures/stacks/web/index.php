<?php
// Acme frontend: its release, workspace, this workspace's API answer and cache value.
if ($_SERVER['REQUEST_URI'] === '/health') {
    echo 'ok';
    return;
}
$release = trim(file_get_contents(__DIR__ . '/release'));
$api = @file_get_contents('http://127.0.0.1:' . getenv('API_PORT') . '/visit');
$cache = getenv('CACHE_PORT')
    ? trim((string) @file_get_contents('http://127.0.0.1:' . getenv('CACHE_PORT') . '/'))
    : 'none';
echo 'php ' . $release . ' ' . getenv('HUB_WORKSPACE_ID') . ' | ' . $api . ' | ' . $cache;
