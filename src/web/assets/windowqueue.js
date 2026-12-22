export class WindowLoader {
    constructor({ load, concurrency = 2, capacity = 48 }) {
        this.load = load;
        this.concurrency = concurrency;
        this.capacity = capacity;
        this.wanted = new Map();
        this.inflight = new Map();
        this.cache = new Map();
        this.failed = new Set();
        this.stopped = false;
    }
    peek(key) {
        if (!this.cache.has(key))
            return undefined;
        const v = this.cache.get(key);
        this.cache.delete(key);
        this.cache.set(key, v);
        return v;
    }
    remember(key, value) {
        this.cache.delete(key);
        this.cache.set(key, value);
        this.#evict();
    }
    setWanted(items) {
        this.stopped = false;
        this.wanted = new Map(items.map((i) => [i.key, { ctx: i.ctx, distance: i.distance }]));
        for (const [key, ctl] of this.inflight) {
            if (!this.wanted.has(key)) {
                ctl.abort();
                this.inflight.delete(key);
            }
        }
        this.#evict();
        this.#pump();
    }
    stop() {
        this.stopped = true;
        this.wanted = new Map();
        for (const ctl of this.inflight.values())
            ctl.abort();
        this.inflight.clear();
        this.failed.clear();
    }
    #next() {
        let best = null;
        for (const [key, w] of this.wanted) {
            if (this.cache.has(key) || this.inflight.has(key) || this.failed.has(key))
                continue;
            if (!best || w.distance < best.distance)
                best = { key, ...w };
        }
        return best;
    }
    #pump() {
        while (!this.stopped && this.inflight.size < this.concurrency) {
            const item = this.#next();
            if (!item)
                return;
            const ctl = new AbortController();
            this.inflight.set(item.key, ctl);
            this.load(item.ctx, ctl.signal).then((value) => {
                if (this.inflight.get(item.key) !== ctl)
                    return;
                this.inflight.delete(item.key);
                this.remember(item.key, value);
                this.#pump();
            }, () => {
                if (this.inflight.get(item.key) !== ctl)
                    return;
                this.inflight.delete(item.key);
                if (!ctl.signal.aborted)
                    this.failed.add(item.key);
                this.#pump();
            });
        }
    }
    #evict() {
        while (this.cache.size > this.capacity) {
            let victim;
            for (const key of this.cache.keys()) {
                if (!this.wanted.has(key)) {
                    victim = key;
                    break;
                }
            }
            if (victim === undefined) {
                let far = -1;
                for (const key of this.cache.keys()) {
                    const d = this.wanted.get(key).distance;
                    if (d > far) {
                        far = d;
                        victim = key;
                    }
                }
            }
            this.cache.delete(victim);
        }
    }
}
