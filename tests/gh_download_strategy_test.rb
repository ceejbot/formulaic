# Exercise the embedded strategy without installing Homebrew or contacting GitHub.
require "fileutils"
require "pathname"
require "tmpdir"

# Only the Homebrew entry points used by the strategy are stubbed. The fake gh
# is a real subprocess, and all cache operations use the filesystem.
$LOADED_FEATURES.concat(%w[download_strategy.rb utils/formatter.rb utils/github.rb system_command.rb])
class ErrorDuringExecution < StandardError; end
class CurlDownloadStrategy
  attr_reader :url, :cached_location, :symlink_location

  def initialize(url, name, _version, cache:)
    @url = url
    @cached_location = cache/"downloads"/name
    @symlink_location = cache/name
    @gh = cache/"gh"
  end

  def which(cmd); @gh.to_s if cmd == "gh"; end
  def ohai(_message); end

  def system_command!(cmd, args:, **_options)
    raise ErrorDuringExecution, "gh failed" unless system(cmd, *args)
  end
end
require_relative "../src/gh_download_strategy"

Dir.mktmpdir do |dir|
  cache = Pathname.new(dir)
  gh = cache/"gh"
  gh.write(<<~'SH')
    #!/bin/sh
    set -eu
    test "$#" = 9 && test "$1 $2" = 'release download' && test "$3" = 'cli/v1+rc' &&
      test "$4 $5" = '-R owner/repo' && test "$6" = '--pattern' &&
      test "$7" = 'tool+mac.tar.gz' && test "$8" = '--output' || exit 2
    if [ -f "$0.fail" ]; then printf partial > "$9"; exit 1; fi
    printf complete > "$9"
  SH
  gh.chmod(0o755)
  url = "https://github.com/owner/repo/releases/download/cli%2Fv1+rc/tool%2Bmac.tar.gz"
  strategy = GitHubCliDownloadStrategy.new(url, "tool", "1", cache: cache)
  fail_flag = cache/"gh.fail"
  fail_flag.write("")
  begin
    strategy.fetch
    raise "failed gh must abort fetch"
  rescue ErrorDuringExecution
    raise "failed fetch left files in cache" unless strategy.cached_location.dirname.children.empty?
    raise "failed fetch created symlink" if strategy.symlink_location.symlink?
  end

  fail_flag.delete
  strategy.fetch
  raise "retry did not cache exact output" unless strategy.cached_location.read == "complete"
  raise "wrong symlink target" unless strategy.symlink_location.realpath == strategy.cached_location.realpath
  gh.delete
  strategy.fetch # Cache hit: must not need gh at all.
end
