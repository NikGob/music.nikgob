import script from '../../../../install.sh?raw';
import { buildInstallScriptResponse } from '$lib/server/install-script';
import type { RequestHandler } from './$types';

export const GET: RequestHandler = () => buildInstallScriptResponse(script);
