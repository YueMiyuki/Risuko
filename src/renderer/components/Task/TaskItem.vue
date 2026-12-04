<template>
  <div
    :key="task._displayKey || task.gid"
    class="task-item"
    :class="{ 'is-active': shouldPulse, 'is-complete': isComplete, selected: selected, 'has-files': isMultiFileBT, 'has-mirrors': mirrorsExpanded, 'task-item--card': isCardView, 'has-drag-handle': showDragHandle }"
    v-on:dblclick="onDbClick"
  >
    <div class="task-item-main">
      <div class="task-item-head">
        <div class="task-item-row">
          <span
            v-if="showDragHandle"
            class="task-drag-handle"
            tabindex="0"
            role="slider"
            aria-orientation="vertical"
            :aria-valuemin="1"
            :aria-valuemax="positionCount"
            :aria-valuenow="position"
            :aria-valuetext="`${position} / ${positionCount}`"
            :aria-label="$t('task.reorder-handle')"
            @pointerdown.stop="onHandleDown"
            @keydown="onHandleKeydown"
            @mousedown.stop
            @touchstart.stop
            @click.stop
            @dblclick.stop
          >
            <GripVertical :size="14" />
          </span>
          <span class="task-status-dot" :class="`status-${taskStatus}`"></span>
          <div class="task-name" :title="taskFullName">
            <span class="task-name-text">{{ taskFullName }}</span>
            <span
              v-if="task.tag"
              class="task-tag"
              :style="tagStyle"
            >
              {{ task.tag }}
            </span>
          </div>
          <task-item-actions v-if="!isAndroidCard" mode="LIST" :task="task" />
        </div>
        <div class="task-card-progress">
          <task-progress
            :completed="Number(task.completedLength)"
            :total="Number(task.totalLength)"
            :status="taskStatus"
          />
          <task-progress-info :task="task" />
        </div>
      </div>
      <div
        v-if="mirrorRows.length"
        class="task-mirrors"
        :class="{ 'is-open': showMirrors }"
        :inert="!showMirrors"
        @click.stop
      >
        <div class="task-mirrors-inner">
          <div class="task-files">
            <div class="task-files-list">
              <div
                v-for="mirror in mirrorRows"
                :key="mirror.key"
                class="task-file-row"
                :class="`is-${mirror.status}`"
              >
                <div class="task-file-head">
                  <span class="task-file-name" :title="mirror.uri">{{ mirror.label }}</span>
                  <span class="task-file-pct">{{ mirrorPercent(mirror) }}%</span>
                </div>
                <task-progress
                  :completed="mirror.completed"
                  :total="Number(task.totalLength)"
                  :status="mirrorBarStatus(mirror)"
                />
                <div class="task-file-meta task-mirror-meta">
                  <span>{{ formatBytes(mirror.completed) }}</span>
                  <span v-if="mirror.status === 'failing'" class="task-mirror-failing">{{ $t('task.mirror-failing') }}</span>
                  <span v-else-if="isActive && mirror.status === 'idle'">{{ $t('task.mirror-idle') }}</span>
                  <template v-else-if="isActive">
                    <span class="task-mirror-stat"><ArrowDown :size="10" />{{ formatBytes(mirror.speed) }}/s</span>
                    <span class="task-mirror-stat" :title="$t('task.task-connections')"><Network :size="10" />{{ mirror.connections }}</span>
                  </template>
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
      <div v-if="isMultiFileBT" class="task-files">
        <button
          type="button"
          class="task-files-toggle"
          :title="$t('task.bt-files-count', { count: selectedFileCount })"
          :aria-label="$t('task.bt-files-count', { count: selectedFileCount })"
          @click.stop="toggleFiles"
        >
          <ChevronDown v-if="filesExpanded" :size="12" />
          <ChevronRight v-else :size="12" />
          <span>{{ $t('task.bt-files-count', { count: selectedFileCount }) }}</span>
        </button>
        <div v-if="filesExpanded" class="task-files-list">
          <div
            v-for="file in displayFiles"
            :key="file.index"
            class="task-file-row"
            :class="{ 'is-complete': file.isComplete }"
          >
            <div class="task-file-head">
              <span class="task-file-name" :title="file.path">{{ file.name }}</span>
              <span class="task-file-pct">{{ file.percent }}%</span>
            </div>
            <div
              data-slot="progress"
              role="progressbar"
              aria-valuemin="0"
              aria-valuemax="100"
              :aria-valuenow="file.progressValue"
              :aria-valuetext="`${file.percent}%`"
              :aria-label="file.name || undefined"
              :class="['bg-primary/20 relative h-2 w-full overflow-hidden rounded-full ui-progress', file.status ? `ui-progress--${file.status}` : '']"
            >
              <div
                data-slot="progress-indicator"
                class="bg-primary h-full w-full flex-1 -translate-x-(--progress-rest) transition-transform rtl:translate-x-(--progress-rest)"
                :style="{ '--progress-rest': `${100 - file.progressValue}%` }"
              />
            </div>
            <div class="task-file-meta">
              <span>{{ formatBytes(file.completed) }} / {{ formatBytes(file.total) }}</span>
            </div>
          </div>
        </div>
      </div>
      <div v-if="isAndroidCard" class="task-card-actions">
        <task-item-actions mode="LIST" :task="task" />
      </div>
    </div>
  </div>
</template>

<script lang="ts">
import {
	ArrowDown,
	ChevronDown,
	ChevronRight,
	GripVertical,
	Network,
} from "@lucide/vue";
import { TASK_STATUS } from "@shared/constants";
import {
	bytesToSize,
	calcProgress,
	checkTaskIsBT,
	formatProgressPercent,
	getDisplayTaskStatus,
	getTaskName,
} from "@shared/utils";
import logger from "@shared/utils/logger";
import is from "@/shims/platform";
import { usePreferenceStore } from "@/store/preference";
import { useTaskStore } from "@/store/task";
import { getTaskFullPath, openItem } from "@/utils/native";
import { buildMirrorRows, type MirrorRow } from "@/utils/taskMirrors";
import TaskItemActions from "./TaskItemActions.vue";
import TaskProgress from "./TaskProgress.vue";
import TaskProgressInfo from "./TaskProgressInfo.vue";

const MIRROR_PANEL_MS = 200;

export default {
	name: "task-item",
	components: {
		[TaskItemActions.name]: TaskItemActions,
		[TaskProgress.name]: TaskProgress,
		[TaskProgressInfo.name]: TaskProgressInfo,
		ArrowDown,
		ChevronDown,
		ChevronRight,
		GripVertical,
		Network,
	},
	props: {
		task: {
			type: Object,
		},
		selected: {
			type: Boolean,
			default: false,
		},
		showDragHandle: {
			type: Boolean,
			default: false,
		},
		position: {
			type: Number,
			default: 1,
		},
		positionCount: {
			type: Number,
			default: 1,
		},
	},
	emits: ["handle-down", "keyboard-reorder"],
	data() {
		return {
			filesExpanded: true,
			mirrorsClosing: false,
			mirrorsTimer: 0,
		};
	},
	computed: {
		isCardView() {
			return usePreferenceStore().taskListStyle === "card";
		},
		isAndroid() {
			return is.android();
		},
		isAndroidCard() {
			return this.isAndroid && this.isCardView;
		},
		taskFullName() {
			return getTaskName(this.task, {
				defaultName: this.$t("task.get-task-name"),
				maxLen: -1,
			});
		},
		taskName() {
			return getTaskName(this.task, {
				defaultName: this.$t("task.get-task-name"),
			});
		},
		isMultiFileBT() {
			const files = Array.isArray(this.task.files) ? this.task.files : [];
			return checkTaskIsBT(this.task) && files.length > 1;
		},
		selectedFileCount(): number {
			const files = Array.isArray(this.task.files) ? this.task.files : [];
			let count = 0;
			for (let i = 0; i < files.length; i++) {
				if (files[i].selected !== "false") {
					count += 1;
				}
			}
			return count;
		},
		displayFiles() {
			if (!this.isMultiFileBT || !this.filesExpanded) {
				return [];
			}
			const files = Array.isArray(this.task.files) ? this.task.files : [];
			const out = [];
			for (let i = 0; i < files.length; i++) {
				const f = files[i];
				if (f.selected === "false") {
					continue;
				}
				const total = Number(f.length || 0);
				const completed = Number(f.completedLength || 0);
				const isComplete = total > 0 && completed >= total;
				const rawPath = `${f.path || ""}`;
				const lastSep = Math.max(
					rawPath.lastIndexOf("/"),
					rawPath.lastIndexOf("\\"),
				);
				const name = lastSep >= 0 ? rawPath.slice(lastSep + 1) : rawPath;
				const percent = formatProgressPercent(total, completed);
				const progressValue = Math.max(
					0,
					Math.min(100, calcProgress(total, completed)),
				);
				out.push({
					index: f.index,
					path: f.path,
					name,
					total,
					completed,
					percent,
					progressValue,
					isComplete,
					status: isComplete ? TASK_STATUS.COMPLETE : this.taskStatus,
				});
			}
			return out;
		},
		taskStatus() {
			return getDisplayTaskStatus(this.task);
		},
		mirrorRows(): MirrorRow[] {
			return buildMirrorRows(this.task.mirrors);
		},
		showMirrors(): boolean {
			return this.selected && this.mirrorRows.length > 0;
		},
		mirrorsExpanded(): boolean {
			return this.showMirrors || this.mirrorsClosing;
		},
		isActive() {
			return this.taskStatus === TASK_STATUS.ACTIVE;
		},
		shouldPulse() {
			if (!this.isActive) {
				return false;
			}

			const downloadSpeed = Number(this.task.downloadSpeed || 0);
			const uploadSpeed = Number(this.task.uploadSpeed || 0);
			return downloadSpeed > 0 || uploadSpeed > 0;
		},
		isComplete() {
			return this.taskStatus === TASK_STATUS.COMPLETE;
		},
		tagStyle() {
			const tag = this.task.tag || "";
			let hash = 0;
			for (let i = 0; i < tag.length; i++) {
				hash = tag.charCodeAt(i) + ((hash << 5) - hash);
			}
			const hue = Math.abs(hash % 360);
			return {
				backgroundColor: `hsl(${hue} 60% 50% / 0.14)`,
				color: `hsl(${hue} 45% 45%)`,
			};
		},
	},
	watch: {
		showMirrors(open: boolean) {
			clearTimeout(this.mirrorsTimer);
			this.mirrorsClosing = !open;
			if (!open) {
				this.mirrorsTimer = window.setTimeout(() => {
					this.mirrorsClosing = false;
				}, MIRROR_PANEL_MS);
			}
		},
	},
	beforeUnmount() {
		clearTimeout(this.mirrorsTimer);
	},
	methods: {
		onHandleDown(event) {
			this.$emit("handle-down", { task: this.task, event });
		},
		onHandleKeydown(event: KeyboardEvent) {
			const keyDirections: Record<string, string> = {
				ArrowUp: "up",
				ArrowLeft: "up",
				ArrowDown: "down",
				ArrowRight: "down",
				Home: "first",
				End: "last",
			};
			const direction = keyDirections[event.key];
			if (direction) {
				event.preventDefault();
				this.$emit("keyboard-reorder", { task: this.task, direction });
			}
		},
		onDbClick() {
			const { status } = this.task;
			const { COMPLETE, WAITING, PAUSED } = TASK_STATUS;
			if (status === COMPLETE) {
				this.openTask();
			} else if ([WAITING, PAUSED].includes(status)) {
				this.toggleTask();
			}
		},
		async openTask() {
			const { taskName } = this;
			this.$msg.info(this.$t("task.opening-task-message", { taskName }));
			const fullPath = getTaskFullPath(this.task);
			try {
				const result = await openItem(fullPath);
				if (result) {
					this.$msg.error(this.$t("task.file-not-exist"));
				}
			} catch (err) {
				logger.warn("[Risuko] open task failed:", err);
				this.$msg.error(`${err}`);
			}
		},
		toggleTask() {
			useTaskStore().toggleTask(this.task);
		},
		toggleFiles() {
			this.filesExpanded = !this.filesExpanded;
		},
		formatBytes(value) {
			return bytesToSize(value);
		},
		mirrorPercent(mirror: MirrorRow) {
			return formatProgressPercent(
				Number(this.task.totalLength),
				mirror.completed,
			);
		},
		mirrorBarStatus(mirror: MirrorRow) {
			if (mirror.status === "failing") {
				return TASK_STATUS.ERROR;
			}
			if (this.isActive && mirror.status === "idle") {
				return TASK_STATUS.PAUSED;
			}
			return this.taskStatus;
		},
	},
};
</script>
