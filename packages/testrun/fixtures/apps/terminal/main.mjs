import {createInterface} from 'node:readline';
const input = createInterface({input: process.stdin, output: process.stdout, terminal: true});
console.log('Acme terminal');
input.question('Contact: ', name => {
  console.log(`Hello ${name}`);
  input.close();
});
