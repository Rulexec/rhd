<script lang="ts">
  import ViewerTabs from './ViewerTabs.svelte';
  import type { ViewerView } from '../../stores/ProxyLogsStore.js';

  interface Props {
    active?: ViewerView;
    onTabChange?: (detail: { view: ViewerView }) => void;
  }

  let { active = 'chats', onTabChange }: Props = $props();
</script>

<ViewerTabs {active} on:tabChange={(e) => onTabChange?.(e.detail)} />
