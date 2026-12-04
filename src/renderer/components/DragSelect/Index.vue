<template>
  <div
    ref="container"
    :style="containerStyle"
  >
    <slot v-bind="{ selected: intersected }" />
  </div>
</template>

<script lang="ts">
import is from "@/shims/platform";

const getCoords = (e, containerRect, scrollLeft = 0, scrollTop = 0) => ({
	x: e.clientX - containerRect.left + scrollLeft,
	y: e.clientY - containerRect.top + scrollTop,
});

const getDimensions = (p1, p2) => ({
	width: Math.abs(p1.x - p2.x),
	height: Math.abs(p1.y - p2.y),
});

const collisionCheck = (node1, node2) =>
	node1.left < node2.left + node2.width &&
	node1.left + node1.width > node2.left &&
	node1.top < node2.top + node2.height &&
	node1.top + node1.height > node2.top;

export default {
	name: "drag-select",
	props: {
		attribute: {
			type: String,
			required: true,
		},
	},
	data() {
		return {
			intersected: [],
			cleanupListeners: null,
		};
	},
	computed: {
		containerStyle() {
			const touchAction = is.android() ? "auto" : "none";
			const overflowX = is.android() ? "visible" : "hidden";
			return `position: relative; user-select: none; overflow-x: ${overflowX}; touch-action: ${touchAction};`;
		},
	},
	watch: {
		intersected(i) {
			this.$emit("change", i);
		},
	},
	mounted() {
		const { container } = this.$refs;
		const self = this;

		let containerRect = container.getBoundingClientRect();
		const DRAG_START_THRESHOLD = 4;
		const box = this.createBox();
		let start = { x: 0, y: 0 };
		let end = { x: 0, y: 0 };
		let dragging = false;
		let activeDrag = false;
		let dragRafId: number | null = null;
		let pendingPoint: { clientX: number; clientY: number } | null = null;
		let lastPoint: { clientX: number; clientY: number } | null = null;

		function touchStart(e) {
			e.preventDefault();
			startDrag(e.touches[0]);
		}

		function touchMove(e) {
			e.preventDefault();
			drag(e.touches[0]);
		}

		function scheduleDrag(point: { clientX: number; clientY: number }) {
			pendingPoint = point;
			if (dragRafId === null) {
				dragRafId = requestAnimationFrame(() => {
					dragRafId = null;
					const nextPoint = pendingPoint;
					pendingPoint = null;
					if (activeDrag && nextPoint) {
						applyDrag(nextPoint);
					}
				});
			}
		}

		function onScroll() {
			if (activeDrag && dragging && lastPoint) {
				scheduleDrag(lastPoint);
			}
		}

		function startDrag(e) {
			if (activeDrag) {
				resetDrag(false);
			}
			containerRect = container.getBoundingClientRect();
			start = getCoords(
				e,
				containerRect,
				container.scrollLeft,
				container.scrollTop,
			);
			end = start;
			dragging = false;
			activeDrag = true;
			lastPoint = { clientX: e.clientX, clientY: e.clientY };
			document.addEventListener("mousemove", drag);
			document.addEventListener("scroll", onScroll, {
				capture: true,
				passive: true,
			});
			if (!is.android()) {
				document.addEventListener("touchmove", touchMove);
			}

			box.style.top = `${start.y}px`;
			box.style.left = `${start.x}px`;
			box.style.width = "0";
			box.style.height = "0";

			container.prepend(box);
		}

		function applyDrag(point: { clientX: number; clientY: number }) {
			containerRect = container.getBoundingClientRect();
			const scrollLeft = container.scrollLeft;
			const scrollTop = container.scrollTop;
			end = getCoords(point, containerRect, scrollLeft, scrollTop);
			const dimensions = getDimensions(start, end);

			if (!dragging) {
				dragging =
					dimensions.width >= DRAG_START_THRESHOLD ||
					dimensions.height >= DRAG_START_THRESHOLD;
			}
			if (!dragging) {
				return;
			}

			const left = Math.min(end.x, start.x);
			const top = Math.min(end.y, start.y);
			const selectionRect = {
				left: containerRect.left - scrollLeft + left,
				top: containerRect.top - scrollTop + top,
				width: dimensions.width,
				height: dimensions.height,
			};

			const children = container.children;
			const attr = self.attribute;
			const intersected: string[] = [];
			for (let i = 0; i < children.length; i++) {
				const child = children[i];
				if (child === box) {
					continue;
				}
				const key = child.getAttribute(attr);
				if (
					key !== null &&
					collisionCheck(selectionRect, child.getBoundingClientRect())
				) {
					intersected.push(key);
				}
			}

			box.style.left = `${left}px`;
			box.style.top = `${top}px`;
			box.style.width = `${dimensions.width}px`;
			box.style.height = `${dimensions.height}px`;

			self.updateIntersected(intersected);
		}

		function drag(e) {
			const point = { clientX: e.clientX, clientY: e.clientY };
			lastPoint = point;
			scheduleDrag(point);
		}

		function resetDrag(flushPending: boolean) {
			if (flushPending && activeDrag && pendingPoint) {
				const point = pendingPoint;
				pendingPoint = null;
				applyDrag(point);
			}
			if (dragRafId !== null) {
				cancelAnimationFrame(dragRafId);
				dragRafId = null;
			}
			pendingPoint = null;
			lastPoint = null;
			activeDrag = false;
			start = { x: 0, y: 0 };
			end = { x: 0, y: 0 };
			dragging = false;

			box.style.width = "0";
			box.style.height = "0";

			document.removeEventListener("mousemove", drag);
			document.removeEventListener("scroll", onScroll, true);
			if (!is.android()) {
				document.removeEventListener("touchmove", touchMove);
			}
			box.remove();
		}

		function endDrag() {
			if (!activeDrag) {
				return;
			}
			resetDrag(true);
		}

		const enableTouch = !is.android();

		container.addEventListener("mousedown", startDrag);
		if (enableTouch) {
			container.addEventListener("touchstart", touchStart);
		}

		document.addEventListener("mouseup", endDrag);
		if (enableTouch) {
			document.addEventListener("touchend", endDrag);
		}

		this.cleanupListeners = () => {
			resetDrag(false);
			container.removeEventListener("mousedown", startDrag);
			if (enableTouch) {
				container.removeEventListener("touchstart", touchStart);
			}
			document.removeEventListener("mouseup", endDrag);
			if (enableTouch) {
				document.removeEventListener("touchend", endDrag);
			}
		};
	},
	beforeUnmount() {
		if (this.cleanupListeners) {
			this.cleanupListeners();
			this.cleanupListeners = null;
		}
	},
	methods: {
		createBox() {
			const box = document.createElement("div");
			box.setAttribute("data-drag-box-component", "");
			box.style.position = "absolute";
			box.style.backgroundColor = "#bad7fb";
			box.style.opacity = "0.7";
			box.style.zIndex = "1000";

			return box;
		},
		updateIntersected(intersected: string[]) {
			if (intersected.length !== this.intersected.length) {
				this.intersected = intersected;
				return;
			}

			for (let i = 0; i < intersected.length; i += 1) {
				if (intersected[i] !== this.intersected[i]) {
					this.intersected = intersected;
					return;
				}
			}
		},
	},
};
</script>
