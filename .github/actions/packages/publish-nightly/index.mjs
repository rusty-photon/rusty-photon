import { runContext } from '../../lib/github.mjs';
import { getInput, run, setOutput } from '../../lib/helpers.mjs';
import { parsePlatforms } from '../assets.mjs';
import { publishNightly } from '../publish.mjs';

await run(async () => {
  const { api, repo } = runContext();
  const published = await publishNightly({
    api,
    repo,
    token: getInput('token', { required: true }),
    sha: getInput('sha', { required: true }),
    date: getInput('date', { required: true }),
    version: getInput('version', { required: true }),
    dir: getInput('dir', { required: true }),
    platforms: parsePlatforms(getInput('platforms', { required: true })),
  });
  setOutput('published', published.join(' '));
});
