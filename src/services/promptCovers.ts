type CoverTicket = { promise: Promise<string>; cancel: () => void };
type Job = {
  promise: Promise<string>;
  resolve: (data: string) => void;
  reject: (cause: unknown) => void;
  users: number;
  foreground: number;
  running: boolean;
};

function queuedJob(): Job {
  let resolve!: Job["resolve"], reject!: Job["reject"];
  const promise = new Promise<string>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject, users: 0, foreground: 0, running: false };
}

// One loader per mounted studio. Visible thumbnails and explicit user actions
// share originals, and one of the four network slots is reserved for the latter.
export class PromptCoverLoader {
  private jobs = new Map<string, Job>();
  private cache = new Map<string, string>();
  private bytes = 0;
  private running = 0;

  constructor(private fetchCover: (url: string) => Promise<string>, private byteLimit = 48 * 1024 * 1024) {}

  request(url: string, priority: "thumbnail" | "foreground"): CoverTicket {
    const cached = this.cache.get(url);
    if (cached !== undefined) {
      this.cache.delete(url);
      this.cache.set(url, cached);
      return { promise: Promise.resolve(cached), cancel() {} };
    }
    const job = this.jobs.get(url) ?? queuedJob();
    this.jobs.set(url, job);
    job.users++;
    if (priority === "foreground") job.foreground++;
    this.pump();
    let cancelled = false;
    return { promise: job.promise, cancel: () => {
      if (cancelled) return;
      cancelled = true;
      job.users--;
      if (priority === "foreground") job.foreground--;
      if (!job.users && !job.running && this.jobs.get(url) === job) {
        this.jobs.delete(url);
        job.reject(new DOMException("Cover request cancelled", "AbortError"));
      }
    } };
  }

  private pump() {
    if (this.running >= 4) return;
    const queued = [...this.jobs].filter(([, job]) => !job.running);
    const next = queued.find(([, job]) => job.foreground > 0) ?? (this.running < 3 ? queued[0] : undefined);
    if (next) void this.start(...next);
  }

  private async start(url: string, job: Job) {
    job.running = true;
    this.running++;
    try {
      const data = await this.fetchCover(url);
      if (this.jobs.get(url) === job && job.users) this.remember(url, data);
      job.resolve(data);
    } catch (cause) {
      job.reject(cause);
    } finally {
      if (this.jobs.get(url) === job) this.jobs.delete(url);
      this.running--;
      this.pump();
    }
  }

  forget(url: string) {
    const cached = this.cache.get(url);
    if (cached !== undefined) {
      this.cache.delete(url);
      this.bytes -= (url.length + cached.length) * 2;
    }
  }

  private remember(url: string, data: string) {
    // Include the encoded base64, its header and the key, at two bytes per code unit.
    const size = (url.length + data.length) * 2;
    if (size > this.byteLimit) return;
    for (const oldest of this.cache.keys()) {
      if (this.bytes + size <= this.byteLimit) break;
      this.forget(oldest);
    }
    this.cache.set(url, data);
    this.bytes += size;
  }

  clear() {
    this.cache.clear();
    this.bytes = 0;
    for (const job of this.jobs.values()) {
      if (!job.running) job.reject(new DOMException("Studio closed", "AbortError"));
    }
    this.jobs.clear();
  }
}
