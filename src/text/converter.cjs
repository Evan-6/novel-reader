// 本機程序以 JSON 行傳輸，換行、引號與空字串均保留。
const readline = require('node:readline');
const OpenCC = require('opencc');
const converter = new OpenCC('s2tw_jieba.json');
const input = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
input.on('line', line => {
  const source = JSON.parse(line);
  const result = source.map(text => converter.convertSync(text));
  process.stdout.write(JSON.stringify(result) + '\n');
});
