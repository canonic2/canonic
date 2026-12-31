$pin = Join-Path $work 'release.pem'
$expected = '@RELEASE_KEY@'
[IO.File]::WriteAllText($pin, $expected, [Text.Encoding]::ASCII)
if ($null -ne $env:CANONIC_RELEASE_ML_DSA_PUBLIC_KEY -and
    ([IO.File]::ReadAllText($env:CANONIC_RELEASE_ML_DSA_PUBLIC_KEY).Trim() -replace '\r', '') -cne ($expected -replace '\r', '')) {
    throw 'ML-DSA-65 release verification failed. Check your public key.'
}
$signature = Join-Path $work 'release.sig'
$record = Join-Path $work 'release.manifest'
$signatureUrl = "https://github.com/canonic2/canonic/releases/download/$product/v$version/$name.ml-dsa-65.sig"
if ($product -eq 'workbench') {
    try {
        Invoke-WebRequest -UseBasicParsing -Uri $signatureUrl -OutFile $signature
    } catch {
        Remove-Item -LiteralPath $signature -Force -ErrorAction SilentlyContinue
        Invoke-WebRequest -UseBasicParsing -Uri "https://canonic.sh/release-signatures/$product/$version/$name.ml-dsa-65.sig" -OutFile $signature
    }
} else {
    Invoke-WebRequest -UseBasicParsing -Uri $signatureUrl -OutFile $signature
}
[IO.File]::WriteAllText($record, "canonic-release-v1`n$product`n$version`n$target`n$name`n$digest`n", [Text.Encoding]::ASCII)
$openssl = Get-Command openssl -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if ($openssl -and ((& $openssl.Source list -signature-algorithms) -match 'ML-DSA-65')) {
    & $openssl.Source pkeyutl -verify -rawin -pubin -inkey $pin -in $record -sigfile $signature
} else {
    $node = Get-Command node -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if (!$node) { throw 'Install OpenSSL 3.5+ or Node.js 24.6+ to verify ML-DSA-65 signatures.' }
    $verifier = Join-Path $work 'verify.cjs'
    [IO.File]::WriteAllText($verifier, '@NODE_VERIFIER@', [Text.Encoding]::ASCII)
    & $node.Source $verifier $pin $record $signature
}
if ($LASTEXITCODE -ne 0) { throw 'ML-DSA-65 release verification failed. Use OpenSSL 3.5+ or Node.js 24.6+.' }
