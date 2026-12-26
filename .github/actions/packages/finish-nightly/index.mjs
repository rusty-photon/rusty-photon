import { runContext } from '../../lib/github.mjs';
import { getInput, run, setOutput } from '../../lib/helpers.mjs';
import { parsePlatforms } from '../assets.mjs';
import { finishNightly } from '../publish.mjs';

await run(async () => {
  const { api, repo } = runContext();
  const finished = await finishNightly({
    api,
    repo,
    token: getInput('token', { required: true }),
    version: getInput('version', { required: true }),
    platforms: parsePlatforms(getInput('platforms'), { none: true }),
  });
  setOutput('finished', finished.join(' '));
});
