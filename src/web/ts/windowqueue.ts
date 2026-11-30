// Loads only what is near the viewport, nearest first, a couple at a time; items that scroll away
// are cancelled and results sit in a small LRU cache, so cost stays fixed however fast you scroll.

interface Wanted<Ctx> { ctx: Ctx; distance: number }
export interface WantedItem<Ctx> extends Wanted<Ctx> { key: string }
export interface WindowLoaderOptions<Ctx, Value> {
  load: (ctx: Ctx, signal: AbortSignal) => Promise<Value>;
  concurrency?: number;
  capacity?: number;
}

export class WindowLoader<Ctx, Value> {
  declare load: WindowLoaderOptions<Ctx, Value>['load'];
  declare concurrency: number;
  declare capacity: number;
  declare wanted: Map<string, Wanted<Ctx>>;
  declare inflight: Map<string, AbortController>;
  declare cache: Map<string, Value>;
  declare failed: Set<string>;
  declare stopped: boolean;

  /** `load` should reject with an AbortError when aborted. `capacity`: finished results kept (LRU). */
  constructor({ load, concurrency = 2, capacity = 48 }: WindowLoaderOptions<Ctx, Value>) {
    this.load = load;
    this.concurrency = concurrency;
    this.capacity = capacity;
    this.wanted = new Map();
    this.inflight = new Map();
    this.cache = new Map();    // key -> value, oldest first
    this.failed = new Set();   // keys that failed: not retried until stop()
    this.stopped = false;
  }

  /** Counts as a use. */
  peek(key: string) {
    if (!this.cache.has(key)) return undefined;
    const v = this.cache.get(key)!;
    this.cache.delete(key);
    this.cache.set(key, v);
    return v;
  }

  remember(key: string, value: Value) {
    this.cache.delete(key);
    this.cache.set(key, value);
    this.#evict();
  }

  /** Lower distance loads first. */
  setWanted(items: WantedItem<Ctx>[]) {
    this.stopped = false;
    this.wanted = new Map(items.map((i) => [i.key, { ctx: i.ctx, distance: i.distance }]));
    for (const [key, ctl] of this.inflight) {
      if (!this.wanted.has(key)) { ctl.abort(); this.inflight.delete(key); }
    }
    this.#evict();
    this.#pump();
  }

  stop() {
    this.stopped = true;
    this.wanted = new Map();
    for (const ctl of this.inflight.values()) ctl.abort();
    this.inflight.clear();
    this.failed.clear();
  }

  #next() {
    let best: WantedItem<Ctx> | null = null;
    for (const [key, w] of this.wanted) {
      if (this.cache.has(key) || this.inflight.has(key) || this.failed.has(key)) continue;
      if (!best || w.distance < best.distance) best = { key, ...w };
    }
    return best;
  }

  #pump() {
    while (!this.stopped && this.inflight.size < this.concurrency) {
      const item = this.#next();
      if (!item) return;
      const ctl = new AbortController();
      this.inflight.set(item.key, ctl);
      this.load(item.ctx, ctl.signal).then(
        (value) => {
          if (this.inflight.get(item.key) !== ctl) return; // cancelled meanwhile
          this.inflight.delete(item.key);
          this.remember(item.key, value);
          this.#pump();
        },
        () => {
          if (this.inflight.get(item.key) !== ctl) return;
          this.inflight.delete(item.key);
          if (!ctl.signal.aborted) this.failed.add(item.key);
          this.#pump();
        },
      );
    }
  }

  // Keep the cache within capacity: the least recently used go first, but never something the
  // window still wants (unless the window alone is bigger than the cache; then the farthest goes).
  #evict() {
    while (this.cache.size > this.capacity) {
      let victim: string | undefined;
      for (const key of this.cache.keys()) {
        if (!this.wanted.has(key)) { victim = key; break; }
      }
      if (victim === undefined) {
        let far = -1;
        for (const key of this.cache.keys()) {
          const d = this.wanted.get(key)!.distance;
          if (d > far) { far = d; victim = key; }
        }
      }
      this.cache.delete(victim!);
    }
  }
}
