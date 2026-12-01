import { APP_THEME, TRAY_CANVAS_CONFIG } from "@shared/constants";
import { bytesToSize } from "./format";

const { WIDTH, HEIGHT, ICON_WIDTH, ICON_HEIGHT, TEXT_WIDTH, TEXT_FONT_SIZE } =
	TRAY_CANVAS_CONFIG;
const fontFamily = "Arial";
const ICON_SCALE = 0.85;

export const draw = ({
	canvas,
	theme,
	icon,
	uploadSpeed,
	downloadSpeed,
	showSpeed = true,
	scale,
}) => {
	if (!canvas) {
		throw new Error("canvas is required");
	}

	const width = (showSpeed ? WIDTH : ICON_WIDTH) * scale;
	const height = HEIGHT * scale;
	const textColor = theme === APP_THEME.LIGHT ? "#000" : "#fff";
	const fontSize = TEXT_FONT_SIZE * scale + 1;
	const iconWidth = Math.round(ICON_WIDTH * scale * ICON_SCALE);
	const iconHeight = Math.round(ICON_HEIGHT * scale * ICON_SCALE);
	const iconX = 0;
	const iconY = Math.round((height - iconHeight) / 2);
	const textWidth = TEXT_WIDTH * scale;

	if (canvas.width !== width) {
		canvas.width = width;
	}

	if (canvas.height !== height) {
		canvas.height = height;
	}

	const ctx = canvas.getContext("2d");
	ctx.clearRect(0, 0, canvas.width, canvas.height);

	if (icon) {
		ctx.drawImage(icon, iconX, iconY, iconWidth, iconHeight);
	}

	ctx.font = `${fontSize}px "${fontFamily}"`;
	ctx.textBaseline = "top";
	ctx.textAlign = "right";
	ctx.fillStyle = textColor;

	if (showSpeed) {
		ctx.fillText(`${bytesToSize(uploadSpeed)}/s`, width, 0, textWidth);
		ctx.fillText(
			`${bytesToSize(downloadSpeed)}/s`,
			width,
			TEXT_FONT_SIZE * scale + 0.5,
			textWidth,
		);
	}
};
