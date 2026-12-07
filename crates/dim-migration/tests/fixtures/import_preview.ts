import { writeFileSync } from 'node:fs'

export const inject = ['sessionImport']

export async function apply(ctx, config) {
  const plan = await ctx.sessionImport.preview(config.transcript)
  writeFileSync(config.output, JSON.stringify(plan))
}
