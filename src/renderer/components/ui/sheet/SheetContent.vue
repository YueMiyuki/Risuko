<script setup lang="ts">
import { X } from "@lucide/vue";
import { reactiveOmit } from "@vueuse/core";
import type { DialogContentEmits, DialogContentProps } from "reka-ui";
import {
	DialogClose,
	DialogContent,
	DialogPortal,
	useForwardPropsEmits,
} from "reka-ui";
import type { HTMLAttributes } from "vue";
import { cn } from "@/lib/utils";
import SheetOverlay from "./SheetOverlay.vue";

interface SheetContentProps extends DialogContentProps {
	class?: HTMLAttributes["class"];
	side?: "top" | "right" | "bottom" | "left";
}

defineOptions({
	inheritAttrs: false,
});

const props = withDefaults(defineProps<SheetContentProps>(), {
	side: "right",
});
const emits = defineEmits<DialogContentEmits>();

const delegatedProps = reactiveOmit(props, "class", "side");

const forwarded = useForwardPropsEmits(delegatedProps, emits);
</script>

<template>
  <DialogPortal>
    <SheetOverlay />
    <DialogContent
      data-slot="sheet-content"
      :class="
        cn(
          'sheet-anim bg-background fixed z-50 flex flex-col gap-4 shadow-lg',
          side === 'right' &&
            'inset-y-0 right-0 h-full w-3/4 border-l sm:max-w-sm rtl:right-auto rtl:left-0 rtl:border-r rtl:border-l-0',
          side === 'left' &&
            'inset-y-0 left-0 h-full w-3/4 border-r sm:max-w-sm rtl:right-0 rtl:left-auto rtl:border-r-0 rtl:border-l',
          side === 'top' && 'inset-x-0 top-0 h-auto border-b',
          side === 'bottom' && 'inset-x-0 bottom-0 h-auto border-t',
          props.class,
        )
      "
      v-bind="{ ...$attrs, ...forwarded }"
      :data-side="side"
    >
      <slot />

      <DialogClose
        class="focus:ring-ring/50 data-[state=open]:bg-secondary absolute top-4 right-4 rounded-xs rtl:right-auto rtl:left-4 opacity-70 transition-opacity hover:opacity-100 focus:ring-2 focus:outline-hidden disabled:pointer-events-none"
        :title="$t('window.close')"
        :aria-label="$t('window.close')"
      >
        <X />
        <span class="sr-only">{{ $t('window.close') }}</span>
      </DialogClose>
    </DialogContent>
  </DialogPortal>
</template>
