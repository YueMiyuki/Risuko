<template>
  <div class="credential-manager">
    <div v-if="logins.length === 0" class="credential-manager-empty">
      {{ $t('preferences.saved-logins-empty') }}
    </div>
    <ul v-else class="credential-manager-list">
      <li
        v-for="login in logins"
        :key="login.id"
        class="credential-manager-item"
      >
        <div class="credential-manager-item-info">
          <span class="credential-manager-item-name">{{ login.label }}</span>
          <span class="credential-manager-item-protocol">{{ login.protocol }}</span>
          <span class="credential-manager-item-host" dir="ltr">{{ login.account }}</span>
        </div>
      </li>
    </ul>
    <div
      class="credential-manager-status"
      :class="{ 'credential-manager-status--off': !vaultEnabled }"
    >
      <ShieldCheck v-if="vaultEnabled" :size="12" />
      <ShieldOff v-else :size="12" />
      <span>
        {{ vaultEnabled ? $t('preferences.vault-enabled') : $t('preferences.vault-disabled') }}
      </span>
    </div>
  </div>
</template>

<script lang="ts">
import { ShieldCheck, ShieldOff } from "@lucide/vue";
import { type SavedLogin, savedLogins } from "@shared/utils/savedLogin";
import { usePreferenceStore } from "@/store/preference";
import { useUploadSinkStore } from "@/store/uploadSink";

export default {
	name: "credential-manager",
	components: { ShieldCheck, ShieldOff },
	computed: {
		logins(): SavedLogin[] {
			return savedLogins(useUploadSinkStore().sinks);
		},
		vaultEnabled(): boolean {
			return usePreferenceStore().vaultEnabled;
		},
	},
	mounted() {
		void useUploadSinkStore().ensureSinks();
	},
};
</script>
