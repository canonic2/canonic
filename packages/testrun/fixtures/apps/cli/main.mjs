import {writeFile} from 'node:fs/promises';

const [command, ...args] = process.argv.slice(2);
if (command === '--help') {
  console.log('Acme CLI: greet NAME | write PATH TEXT | fail');
} else if (command === 'greet' && args.length === 1) {
  console.log(`Hello ${args[0]}`);
} else if (command === 'write' && args.length === 2) {
  await writeFile(args[0], args[1] + '\n', {flag: 'wx'});
  console.log('Acme file created');
} else {
  console.error(command === 'fail' ? 'Acme requested failure' : 'Acme invalid arguments');
  process.exitCode = 2;
}
