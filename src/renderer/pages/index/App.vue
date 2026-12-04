<template>
  <div id="app">
    <ConfigProvider :dir="direction">
      <router-view />
      <engine-client />
      <ipc-bridge />
      <dynamic-tray v-if="enableDynamicTray" :show-speed="traySpeedometer" />
      <cloudflare-dialog v-if="cloudflareMounted || cloudflareVisible" />
      <legal-gate />
      <Teleport to="body">
        <Toaster
          position="top-center"
          :theme="themeClass === 'dark' ? 'dark' : 'light'"
          :dir="direction"
          rich-colors
        />
      </Teleport>
    </ConfigProvider>
  </div>
</template>

<script lang="ts">
import { APP_RUN_MODE, APP_THEME } from "@shared/constants";
import { getLanguage } from "@shared/locales";
import {
	DEFAULT_FONT_FAMILY,
	DEFAULT_FONT_SIZE,
	FONT_FAMILY_OPTIONS,
	FONT_SIZE_OPTIONS,
	normalizeConfigOption,
} from "@shared/types/config";
import { parseBooleanConfig } from "@shared/utils";
import { invoke } from "@tauri-apps/api/core";
import { ConfigProvider } from "reka-ui";
import { defineAsyncComponent } from "vue";
import LegalGate from "@/components/Legal/LegalGate.vue";
import { getLocaleManager } from "@/components/Locale";
import DynamicTray from "@/components/Native/DynamicTray.vue";
import EngineClient from "@/components/Native/EngineClient.vue";
import Ipc from "@/components/Native/Ipc.vue";
import { Toaster } from "@/components/ui/sonner";
import is from "@/shims/platform";
import { useAppStore } from "@/store/app";
import { usePreferenceStore } from "@/store/preference";

const CloudflareDialog = defineAsyncComponent(
	() => import("@/components/Task/CloudflareDialog.vue"),
);

export default {
	name: "risuko-app",
	components: {
		[LegalGate.name]: LegalGate,
		[DynamicTray.name]: DynamicTray,
		[EngineClient.name]: EngineClient,
		[Ipc.name]: Ipc,
		"cloudflare-dialog": CloudflareDialog,
		Toaster,
		ConfigProvider,
	},
	data() {
		return {
			cloudflareMounted: false,
		};
	},
	computed: {
		isMac: () => is.macOS(),
		isAndroid: () => is.android(),
		systemTheme() {
			return useAppStore().systemTheme;
		},
		traySpeedometer() {
			return parseBooleanConfig(usePreferenceStore().config.traySpeedometer);
		},
		runMode() {
			return (
				Number(usePreferenceStore().config.runMode) || APP_RUN_MODE.STANDARD
			);
		},
		theme() {
			return usePreferenceStore().theme;
		},
		locale() {
			return usePreferenceStore().locale;
		},
		direction() {
			return usePreferenceStore().direction;
		},
		themeClass() {
			const effectiveTheme =
				this.theme === APP_THEME.AUTO ? this.systemTheme : this.theme;
			return effectiveTheme === APP_THEME.DARK ? "dark" : "";
		},
		fontFamilyClass() {
			if (this.isAndroid) {
				return "";
			}
			const family = normalizeConfigOption(
				usePreferenceStore().config.fontFamily,
				FONT_FAMILY_OPTIONS,
				DEFAULT_FONT_FAMILY,
			);
			return `font-family-${family}`;
		},
		fontSizeClass() {
			const size = normalizeConfigOption(
				usePreferenceStore().config.fontSize,
				FONT_SIZE_OPTIONS,
				DEFAULT_FONT_SIZE,
			);
			return `font-size-${size}`;
		},
		enableDynamicTray() {
			return this.isMac && this.runMode !== APP_RUN_MODE.HIDE_TRAY;
		},
		cloudflareVisible() {
			return useAppStore().cloudflareDialog.visible;
		},
		platformClass() {
			return this.isAndroid ? "platform-android" : "";
		},
		rootClassName() {
			return `${this.themeClass} ${this.platformClass} ${this.fontFamilyClass} ${this.fontSizeClass}`;
		},
	},
	methods: {
		updateRootClassName() {
			document.documentElement.className = this.rootClassName;
			document.documentElement.dir = this.direction;
			document.documentElement.lang = getLanguage(this.locale);
			this.syncAndroidSystemBars();
		},
		syncAndroidSystemBars() {
			if (!this.isAndroid) {
				return;
			}
			invoke("set_android_system_bars", {
				darkMode: this.themeClass === "dark",
			}).catch(() => undefined);
		},
	},
	beforeMount() {
		this.updateRootClassName();
	},
	watch: {
		locale(val, oldVal) {
			const lng = getLanguage(val);
			getLocaleManager().changeLanguage(lng);
			if (!oldVal || oldVal === val) {
				return;
			}
			window.setTimeout(() => {
				window.location.reload();
			}, 0);
		},
		rootClassName() {
			this.updateRootClassName();
		},
		direction() {
			this.updateRootClassName();
		},
		cloudflareVisible(val: boolean) {
			if (val) {
				this.cloudflareMounted = true;
			}
		},
	},
};
</script>
