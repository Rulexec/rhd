<script lang="ts">
  import DecisionDetailView from './DecisionDetailView.svelte';
  import type { DecisionDetail } from '../api/schemas.js';

  interface Props {
    decisionDetail: DecisionDetail;
    onClose?: () => void;
  }

  let { decisionDetail, onClose }: Props = $props();
</script>

<DecisionDetailView {decisionDetail} onClose={() => onClose?.()} />
