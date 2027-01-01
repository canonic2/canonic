pin="$work/release.pem"
printf '%s\n' '@RELEASE_KEY@' >"$pin"
if [ "${CANONIC_RELEASE_ML_DSA_PUBLIC_KEY+x}" = x ]; then
    supplied=$(tr -d '\r' <"$CANONIC_RELEASE_ML_DSA_PUBLIC_KEY") || fail 'ML-DSA-65 release verification failed.'
    [ "$supplied" = "$(cat "$pin")" ] || fail 'ML-DSA-65 release verification failed. Check your public key.'
fi
signature_url="https://github.com/canonic2/canonic/releases/download/$product/v$version/$name.ml-dsa-65.sig"
if [ "$product" = workbench ]; then
    if ! fetch -o "$work/release.sig" "$signature_url" 2>/dev/null; then
        rm -f "$work/release.sig"
        fetch -o "$work/release.sig" "https://canonic.sh/release-signatures/$product/$version/$name.ml-dsa-65.sig" ||
            fail 'Could not download the release signature.'
    fi
else
    fetch -o "$work/release.sig" "$signature_url" ||
        fail 'Could not download the release signature.'
fi
printf 'canonic-release-v1\n%s\n%s\n%s\n%s\n%s\n' "$product" "$version" "$target" "$name" "$digest" >"$work/release.manifest"
if openssl list -signature-algorithms 2>/dev/null | grep -qi 'ML-DSA-65'; then
    openssl pkeyutl -verify -rawin -pubin -inkey "$pin" \
        -in "$work/release.manifest" -sigfile "$work/release.sig" || fail 'ML-DSA-65 release verification failed.'
elif command -v node >/dev/null; then
    printf '%s\n' '@NODE_VERIFIER@' >"$work/verify.cjs"
    node "$work/verify.cjs" "$pin" "$work/release.manifest" "$work/release.sig" ||
        fail 'ML-DSA-65 release verification failed. Use Node.js 24.6 or newer.'
else
    fail 'Install OpenSSL 3.5+ or Node.js 24.6+ to verify ML-DSA-65 signatures.'
fi
