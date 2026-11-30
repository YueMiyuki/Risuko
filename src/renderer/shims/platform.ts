const platform = (() => {
	if (typeof navigator !== "undefined") {
		const ua = navigator.userAgent.toLowerCase();
		if (ua.includes("android")) {
			return "android";
		}
		if (ua.includes("mac")) {
			return "macos";
		}
		if (ua.includes("win")) {
			return "windows";
		}
		if (ua.includes("linux")) {
			return "linux";
		}
	}
	return "unknown";
})();

const fallback = {
	macOS: () => platform === "macos",
	windows: () => platform === "windows",
	linux: () => platform === "linux",
	android: () => platform === "android",
};

export default fallback;
