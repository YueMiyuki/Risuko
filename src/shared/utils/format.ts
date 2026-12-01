const LEFT_TO_RIGHT_MARK = "\u200E";

// keeps "2.1 GB" in reading order inside right-to-left text
export const ltrValue = (text: string) =>
	typeof document !== "undefined" && document.documentElement?.dir === "rtl"
		? `${LEFT_TO_RIGHT_MARK}${text}`
		: text;

export const bytesToSize = (bytes, precision = 1) => {
	const b = parseInt(bytes, 10);
	const sizes = ["B", "KB", "MB", "GB", "TB"];
	if (!Number.isFinite(b) || b <= 0) {
		return ltrValue("0 KB");
	}
	const i = Math.min(
		Math.floor(Math.log(b) / Math.log(1024)),
		sizes.length - 1,
	);
	if (i === 0) {
		return ltrValue(`${b} ${sizes[i]}`);
	}
	return ltrValue(`${(b / 1024 ** i).toFixed(precision)} ${sizes[i]}`);
};
