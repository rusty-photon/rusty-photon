import { getInput, run } from '../../lib/helpers.mjs';
import { dotRpmNames, parsePlatforms, writeSums } from '../assets.mjs';

await run(async () => {
  const dir = getInput('dir', { required: true });
  const platforms = parsePlatforms(getInput('platforms', { required: true }));
  if (platforms.includes('linux')) await dotRpmNames(dir);
  await writeSums(dir, platforms);
});
