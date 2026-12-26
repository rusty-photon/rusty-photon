import { runContext } from '../../lib/github.mjs';
import { getInput, run } from '../../lib/helpers.mjs';
import { pointNightlyMeta } from '../tap.mjs';

await run(async () => {
  await pointNightlyMeta({
    api: runContext().api,
    token: getInput('token', { required: true }),
    sums: getInput('sums', { required: true }),
    sha256: getInput('sha256', { required: true }),
  });
});
