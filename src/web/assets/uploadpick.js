const readBatch = (reader) => new Promise((res, rej) => reader.readEntries(res, rej));
const fileOf = (entry) => new Promise((res, rej) => entry.file(res, rej));
async function walk(entry, prefix, out) {
    if (entry.isFile) {
        out.push({ file: await fileOf(entry), path: prefix + entry.name });
    }
    else if (entry.isDirectory) {
        const reader = entry.createReader();
        for (;;) {
            const batch = await readBatch(reader);
            if (!batch.length)
                break;
            for (const child of batch)
                await walk(child, `${prefix}${entry.name}/`, out);
        }
    }
}
export async function collectDropped(dataTransfer) {
    const entries = [...dataTransfer.items]
        .filter((i) => i.kind === 'file')
        .map((i) => (i.webkitGetAsEntry ? i.webkitGetAsEntry() : null));
    const out = [];
    if (entries.every((e) => e == null)) {
        for (const f of dataTransfer.files)
            out.push({ file: f, path: f.name });
        return out;
    }
    for (const entry of entries)
        if (entry)
            await walk(entry, '', out);
    return out;
}
export function collectPicked(fileList) {
    return [...fileList].map((f) => ({ file: f, path: f.webkitRelativePath || f.name }));
}
export function stripCommonRoot(items) {
    if (!items.length || !items.every((i) => i.path.includes('/')))
        return { items, root: null };
    const root = items[0].path.split('/')[0];
    if (!items.every((i) => i.path.startsWith(`${root}/`)))
        return { items, root: null };
    return { items: items.map((i) => ({ ...i, path: i.path.slice(root.length + 1) })), root };
}
export function suggestProjectName(items) {
    let name = '';
    if (items.length === 1 && /\.zip$/i.test(items[0].file.name) && !items[0].path.includes('/')) {
        name = items[0].file.name.replace(/\.zip$/i, '');
    }
    else {
        name = stripCommonRoot(items).root || '';
        if (!name && items.length === 1)
            name = items[0].file.name.replace(/\.[^.]+$/, '');
    }
    name = name.replace(/[\u0000-\u001f\u007f]/g, ' ').replace(/\s+/g, ' ').trim();
    return name.slice(0, 120) || 'new project';
}
