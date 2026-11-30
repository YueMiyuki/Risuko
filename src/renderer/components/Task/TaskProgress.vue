<template>
  <ui-progress :percentage="percent" :status="status" />
</template>

<script lang="ts">
import { TASK_STATUS } from "@shared/constants";
import { calcProgress } from "@shared/utils";

export default {
	name: "task-progress",
	props: {
		total: {
			type: Number,
		},
		completed: {
			type: Number,
		},
		status: {
			type: String,
			default: TASK_STATUS.ACTIVE,
		},
	},
	computed: {
		percent() {
			return calcProgress(this.total, this.completed);
		},
	},
};
</script>
