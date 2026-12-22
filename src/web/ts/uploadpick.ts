// Turns a drop or a file picker into the files to send and their paths.

export interface UploadItem { file: File; path: string; zip?: boolean }

const readBatch = (reader: FileSystemDirectoryReader) => new Promise<FileSystemEntry[]>((res, rej) => reader.readEntries(res, rej));
const fileOf = (entry: FileSystemFileEntry) => new Promise<File>((res, rej) => entry.file(res, rej));

async function walk(entry: FileSystemEntry, prefix: string, out: UploadItem[]) {
  if (entry.isFile) {
    out.push({ file: await fileOf(entry as FileSystemFileEntry), path: prefix + entry.name });
  } else if (entry.isDirectory) {
    const reader = (entry as FileSystemDirectoryEntry).createReader();
    for (;;) {
      const batch = await readBatch(reader); // readEntries returns chunks until empty
      if (!batch.length) break;
      for (const child of batch) await walk(child, `${prefix}${entry.name}/`, out);
    }
  }
}

/** Entries must be grabbed before any await. */
export async function collectDropped(dataTransfer: DataTransfer) {
  const entries = [...dataTransfer.items]
    .filter((i) => i.kind === 'file')
    .map((i) => (i.webkitGetAsEntry ? i.webkitGetAsEntry() : null));
  const out: UploadItem[] = [];
  if (entries.every((e) => e == null)) {
    for (const f of dataTransfer.files) out.push({ file: f, path: f.name });
    return out;
  }
  for (const entry of entries) if (entry) await walk(entry, '', out);
  return out;
}

export function collectPicked(fileList: FileList): UploadItem[] {
  return [...fileList].map((f) => ({ file: f, path: f.webkitRelativePath || f.name }));
}

/** Like the CLI, the folder you dropped isn't part of the paths: strip a lone top-level folder. */
export function stripCommonRoot(items: UploadItem[]): { items: UploadItem[]; root: string | null } {
  if (!items.length || !items.every((i) => i.path.includes('/'))) return { items, root: null };
  const root = items[0].path.split('/')[0];
  if (!items.every((i) => i.path.startsWith(`${root}/`))) return { items, root: null };
  return { items: items.map((i) => ({ ...i, path: i.path.slice(root.length + 1) })), root };
}

/** A project name from what was dropped: the folder, else the .zip, else a placeholder. */
export function suggestProjectName(items: UploadItem[]) {
  let name = '';
  if (items.length === 1 && /\.zip$/i.test(items[0].file.name) && !items[0].path.includes('/')) {
    name = items[0].file.name.replace(/\.zip$/i, '');
  } else {
    name = stripCommonRoot(items).root || '';
    if (!name && items.length === 1) name = items[0].file.name.replace(/\.[^.]+$/, '');
  }
  // Server rule: no control characters, no leading/trailing spaces.
  // eslint-disable-next-line no-control-regex
  name = name.replace(/[\u0000-\u001f\u007f]/g, ' ').replace(/\s+/g, ' ').trim();
  return name.slice(0, 120) || 'new project';
}
