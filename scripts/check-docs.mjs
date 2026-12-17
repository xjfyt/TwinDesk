import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const docs = join(root, 'docs');
const pages = ['README.md', 'AGENTS.md', ...readdirSync(docs, { recursive: true })
  .filter(name => name.endsWith('.md')).map(name => join('docs', name))];
const links = new Map();
let errors = 0;
for (const file of pages) {
  const report = reason => { console.error(`${file}: ${reason}`); errors++; };
  const path = join(root, file);
  const name = file.replaceAll('\\', '/');
  const text = readFileSync(path, 'utf8').replace(/\r\n/g, '\n');
  const prose = text.replace(/^```[^\n]*\n[\s\S]*?^```$/gm, '');
  if (!prose.startsWith('# ') || prose.match(/^# /gm)?.length !== 1) report('需要唯一的一级标题');
  if (!/^> \*\*维护提示\*\*/m.test(text) ||
      !/^> \*\*最后验证\*\*.*\d{4}-\d{2}-\d{2}/m.test(text)) report('缺少维护提示或最后验证日期');
  if (/^docs\/(01|02|03|04|05|06|10|11)-/.test(name) &&
      !/^> \*\*对应代码\*\*/m.test(text)) report('缺少对应代码');
  if (/^docs\/09-archive\/(plans|specs)\//.test(name)) {
    if (!/\/\d{4}-\d{2}-\d{2}-[a-z0-9-]+\.md$/.test(name) ||
        !/^> \*\*状态\*\* — (CURRENT|DRAFT|SUPERSEDED|ARCHIVED)$/m.test(text)) report('归档文件名或状态无效');
  } else if (name.startsWith('docs/') && name !== 'docs/README.md' &&
             !name.startsWith('docs/07-inspired/projects/') &&
             !/^docs\/(\d{2}-[a-z0-9-]+\/)*\d{2}-[a-z0-9-]+\.md$/.test(name)) report('编号或文件名不规范');
  let depth = 1;
  for (const [, hashes, heading] of prose.matchAll(/^(#{2,}) (.+)$/gm)) {
    if (hashes.length > depth + 1) report(`标题跳级：${heading}`);
    depth = hashes.length;
    if (depth === 2 && !/^[一二三四五六七八九十]+、/.test(heading)) report(`二级标题编号：${heading}`);
    if (depth === 3 && !/^\d+、/.test(heading)) report(`三级标题编号：${heading}`);
  }
  const targets = [];
  for (const [, href] of prose.matchAll(/\[[^\]]*\]\(([^)]+)\)/g)) {
    if (/^(https?:|mailto:|#)/.test(href)) continue;
    const target = resolve(dirname(path), href.split('#')[0]);
    if (isAbsolute(href) || relative(root, target).startsWith('..') || !existsSync(target)) {
      report(`无效仓内链接：${href}`);
    }
    targets.push(target);
  }
  links.set(path, targets);
}
const indexed = new Set([join(docs, 'README.md')]);
for (const path of indexed) {
  for (const next of links.get(path) ?? []) indexed.add(next);
}
for (const path of links.keys()) {
  if (path.startsWith(docs) && !indexed.has(path)) {
    console.error(`文档中心未收录：${relative(root, path)}`);
    errors++;
  }
}
console.log(`文档检查：${pages.length} 页，${errors} 个错误`);
process.exitCode = errors ? 1 : 0;
