// What is being released, from the package's release.json and command-line
// options. The tooling knows no product: every specific is data here.

import fs from 'node:fs';
import path from 'node:path';

export const DEFAULT_TARGETS = [
  'x86_64-unknown-linux-gnu',
  'aarch64-unknown-linux-gnu',
  'x86_64-apple-darwin',
  'aarch64-apple-darwin',
  'x86_64-pc-windows-msvc',
  'aarch64-pc-windows-msvc',
];

/** Command-line options that override release.json, by field. */
export const PRODUCT_OPTIONS = {
  name: { type: 'string' },
  title: { type: 'string' },
  repository: { type: 'string' },
  workflow: { type: 'string' },
  ci: { type: 'string' },
  binary: { type: 'string' },
  optional: { type: 'string' },
  share: { type: 'string' },
  targets: { type: 'string' },
  'mcp-server': { type: 'string' },
  'after-install': { type: 'string', multiple: true },
};

/**
 * `--after-install '[PLATFORMS:] PROGRAM ARGS...'`, where `{binary}` is the
 * installed executable and PLATFORMS is a comma list such as `darwin`.
 */
export function parseAfterInstall(text) {
  const match = /^(?:([a-z0-9]+(?:,[a-z0-9]+)*):\s+)?(.+)$/.exec(text.trim());
  if (!match) throw new Error(`Cannot read --after-install ${JSON.stringify(text)}.`);
  const step = { run: match[2].split(/\s+/) };
  if (match[1]) step.platforms = match[1].split(',');
  return step;
}

/**
 * The product in PACKAGE: a folder, or a name under ROOT/packages/, with an
 * optional release.json. `options` are PRODUCT_OPTIONS values from the
 * command line and win over the file.
 */
export function loadProduct(root, spec, options = {}) {
  if (!spec) throw new Error('Name the package to release, such as packages/acme or acme.');
  const dir = path.resolve(spec.includes('/') || spec.includes(path.sep) ? spec : path.join(root, 'packages', spec));
  if (!fs.statSync(dir, { throwIfNoEntry: false })?.isDirectory()) throw new Error(`No package folder ${dir}.`);
  const file = path.join(dir, 'release.json');
  const config = fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, 'utf8')) : {};
  const pick = key => options[key] ?? config[key];
  const name = pick('name') ?? path.basename(dir);
  const product = {
    dir,
    name,
    title: pick('title') ?? name[0].toUpperCase() + name.slice(1),
    repository: pick('repository'),
    workflow: pick('workflow') ?? `cd-${name}.yml`,
    ci: pick('ci') ?? `ci-${name}.yml`,
    binary: pick('binary') ?? name,
    optional: options.optional?.split(',') ?? config.optional ?? [],
    share: pick('share'),
    targets: options.targets ? options.targets.split(',') : config.targets ?? DEFAULT_TARGETS,
    mcpServer: options['mcp-server']?.trim().split(/\s+/) ?? config.mcpServer,
    afterInstall: options['after-install']?.map(parseAfterInstall) ?? config.afterInstall ?? [],
    attested: config.attested ?? true,
  };
  if (!/^[\w.-]+\/[\w.-]+$/.test(product.repository ?? '')) {
    throw new Error(`Set "repository" (OWNER/NAME) in ${file} or pass --repository.`);
  }
  for (const key of ['name', 'workflow', 'ci']) {
    if (!/^[\w.-]+$/.test(product[key])) throw new Error(`Invalid ${key} ${product[key]}.`);
  }
  if (!Array.isArray(product.optional) || !product.optional.every(file => /^\w[\w.-]*$/.test(file) && file !== path.basename(product.binary))) {
    throw new Error(`"optional" in ${file} lists file names of executables beside ${product.binary}.`);
  }
  if (product.mcpServer !== undefined &&
      !(Array.isArray(product.mcpServer) && product.mcpServer.length && product.mcpServer.every(arg => typeof arg === 'string' && arg))) {
    throw new Error(`"mcpServer" in ${file} lists the arguments that start ${product.binary}'s MCP server.`);
  }
  if (typeof product.attested !== 'boolean') throw new Error(`"attested" in ${file} is true or false.`);
  for (const step of product.afterInstall) {
    if (!Array.isArray(step.run) || !step.run.length || !step.run.every(arg => typeof arg === 'string')) {
      throw new Error(`Each afterInstall step needs a "run" list of strings in ${file}.`);
    }
  }
  return product;
}

/** The commands the installed `binary` runs to register itself on `platform`. */
export function afterInstallCommands(product, binary, platform) {
  return product.afterInstall
    .filter(step => !step.platforms || step.platforms.includes(platform))
    .map(step => step.run.map(arg => arg.replaceAll('{binary}', binary)));
}

export function archiveName(name, version, target) {
  return `${name}-${version}-${target}.${target.endsWith('-msvc') ? 'zip' : 'tar.gz'}`;
}

/** The release target that runs on this host, or an error for other hosts. */
export function hostTarget(platform = process.platform, arch = process.arch) {
  const cpu = { x64: 'x86_64', arm64: 'aarch64' }[arch];
  const os = { darwin: 'apple-darwin', linux: 'unknown-linux-gnu', win32: 'pc-windows-msvc' }[platform];
  if (!cpu || !os) {
    throw new Error(`Candidate installation supports macOS, Linux and Windows on x64 or ARM64, not ${platform} ${arch}.`);
  }
  return `${cpu}-${os}`;
}
