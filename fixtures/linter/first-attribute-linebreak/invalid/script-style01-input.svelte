<script lang="ts"
  module>
  export const a = 1;
</script>

<script
  lang="ts">
  let b = a;
</script>

<p>{b}</p>

<style lang="scss"
  global>
  p { color: red; }
</style>
