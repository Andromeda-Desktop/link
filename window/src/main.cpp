#include "app/app_main.h"

#ifdef __APPLE__
#include "link_ffi.h"
#endif

int main(int argc, char* argv[]) {
#ifdef __APPLE__
  // The launchd agents run this executable as linkd and link-session, so macOS grants them as Andromeda Link.
  if (const int code = link_agent_main(); code >= 0) return code;
#endif
  return desk_app_main(argc, argv);
}
