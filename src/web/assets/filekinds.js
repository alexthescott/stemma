export const AUDIO_EXTS = new Set(['wav', 'mp3', 'flac', 'm4a', 'aac', 'ogg', 'opus', 'aif', 'aiff']);
export const BROWSER_AUDIO = new Set(['mp3', 'm4a', 'aac', 'ogg', 'oga', 'opus']);
export const IMAGE_EXTS = new Set(['png', 'jpg', 'jpeg', 'gif', 'webp']);
export const BROWSER_IMAGES = new Set([...IMAGE_EXTS, 'svg', 'bmp', 'avif']);
export const COVER_EXTS = new Set(['jpg', 'jpeg', 'png', 'webp']);
export const TEXT_EXTS = new Set(['txt', 'md', 'markdown', 'json', 'csv', 'xml', 'yml', 'yaml', 'toml', 'log', 'cfg', 'ini']);
export const extOf = (path) => (path.includes('.') ? path.split('.').pop().toLowerCase() : '');
