// Used when the system OpenSSL does not support ML-DSA.
const { readFileSync } = require("node:fs");
const { createPublicKey, verify } = require("node:crypto");
const [, , pin, record, signature] = process.argv;
const key = createPublicKey(readFileSync(pin));
const bytes = readFileSync(signature);
if (key.asymmetricKeyType !== "ml-dsa-65" || bytes.length !== 3309 ||
    !verify(null, readFileSync(record), key, bytes)) process.exitCode = 1;
