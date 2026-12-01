const REMEMBER_MS = 5000;

export class UiPauseTracker {
	private marks = new Map<string, number>();
	private allUntil = 0;

	mark(gid: string, now = Date.now()) {
		this.marks.set(gid, now + REMEMBER_MS);
	}

	markAll(now = Date.now()) {
		this.allUntil = now + REMEMBER_MS;
	}

	claim(gid: string, now = Date.now()): boolean {
		for (const [key, until] of this.marks) {
			if (until < now) {
				this.marks.delete(key);
			}
		}
		return this.marks.delete(gid) || now <= this.allUntil;
	}
}
