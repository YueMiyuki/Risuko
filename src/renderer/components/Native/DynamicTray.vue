<template>
  <div style="display: none">
    <img id="tray-icon-light-normal" :src="trayIconLightNormal" />
    <img id="tray-icon-light-active" :src="trayIconLightActive" />
    <img id="tray-icon-dark-normal" :src="trayIconDarkNormal" />
    <img id="tray-icon-dark-active" :src="trayIconDarkActive" />
  </div>
</template>

<script lang="ts">
import { bytesToSize } from "@shared/utils";
import trayIconDarkActive from "@static/tray-dark-active@2x.png";
import trayIconDarkNormal from "@static/tray-dark-normal@2x.png";
import trayIconLightActive from "@static/tray-light-active@2x.png";
import trayIconLightNormal from "@static/tray-light-normal@2x.png";
import { useAppStore } from "@/store/app";

const cache: Record<string, ImageBitmap> = {};

export default {
	name: "dynamic-tray",
	props: {
		showSpeed: {
			type: Boolean,
			default: true,
		},
	},
	data() {
		return {
			trayIconLightNormal,
			trayIconLightActive,
			trayIconDarkNormal,
			trayIconDarkActive,
			lastDrawSig: "",
		};
	},
	computed: {
		iconStatus() {
			return useAppStore().stat.numActive > 0 ? "active" : "normal";
		},
		theme() {
			return useAppStore().systemTheme;
		},
		uploadSpeed() {
			return useAppStore().stat.uploadSpeed;
		},
		downloadSpeed() {
			return useAppStore().stat.downloadSpeed;
		},
		speed() {
			return useAppStore().stat.uploadSpeed + useAppStore().stat.downloadSpeed;
		},
		iconKey() {
			const { iconStatus, theme } = this;
			return `tray-icon-${theme}-${iconStatus}`;
		},
	},
	watch: {
		async speed() {
			if (!this.showSpeed) {
				return;
			}
			await this.drawTray();
		},
		async iconKey() {
			await this.drawTray();
		},
		async showSpeed() {
			await this.drawTray();
		},
	},
	mounted() {
		setTimeout(async () => {
			await this.drawTray();
		}, 200);
	},
	methods: {
		async getIcon(key: string): Promise<ImageBitmap | null> {
			if (cache[key]) {
				return cache[key];
			}

			const iconImage = document.getElementById(key) as HTMLImageElement | null;
			if (!iconImage) {
				return null;
			}

			const result = await createImageBitmap(iconImage);
			cache[key] = result;
			return result;
		},
		async drawTray() {
			const worker = window.__app?.trayWorker;
			if (!worker) {
				return;
			}
			const { theme, uploadSpeed, downloadSpeed, iconKey, showSpeed } = this;
			const sig = showSpeed
				? `${theme}|${iconKey}|1|${bytesToSize(downloadSpeed)}|${bytesToSize(uploadSpeed)}`
				: `${theme}|${iconKey}|0`;
			if (sig === this.lastDrawSig) {
				return;
			}

			const icon = await this.getIcon(iconKey);
			if (!icon) {
				return;
			}
			this.lastDrawSig = sig;

			worker.postMessage({
				type: "tray:draw",
				payload: {
					theme,
					icon,
					uploadSpeed,
					downloadSpeed,
					showSpeed,
					scale: 2,
				},
			});
		},
	},
};
</script>
