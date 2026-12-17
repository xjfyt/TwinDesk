import { readFileSync } from 'node:fs';

const message = readFileSync(process.argv[2] || 0, 'utf8')
  .replace(/\r\n/g, '\n').replace(/^#.*$/gm, '').trimEnd();
if (/^(Merge |Revert |fixup! |squash! )/.test(message)) process.exit(0);
const [title, ...body] = message.split('\n');
const type = 'feat|fix|hotfix|refactor|arch|perf|security|docs|ops|infra|chore|research|ai|revert|test|build';
const match = new RegExp(`^(?:${type})\\([a-zA-Z0-9][a-zA-Z0-9._/-]*\\): (.+)$`).exec(title);
function reject(reason) {
  console.error(`${reason}。请参阅 docs/00-doc-rules.md 第八节`);
  process.exit(1);
}
if (!match || !/\p{Script=Han}/u.test(match[1]) || /[.。．]$/.test(title)
    || /^(修改|更新|调整|优化|完善)$/.test(match[1])) reject('标题需要 type(scope): 中文结果');
const sections = ['原因', '事项', '关联', '改动', '验证'];
let start = -1;
for (const section of sections) {
  const i = body.indexOf(`${section}：`);
  if (i <= start || !body[i + 1]?.trim() || (section === '改动' && !body[i+1].startsWith('- '))) {
    reject(`缺少有效的「${section}」小节或顺序错误`);
  }
  start = i;
}
