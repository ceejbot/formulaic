require "download_strategy"
require "utils/formatter"
require "utils/github"
require "system_command"
require "uri"
require "tmpdir"

class GitHubCliDownloadStrategy < CurlDownloadStrategy
  def initialize(url, name, version, **meta)
    super
    # Extract owner, repo, and release tag from the URL, e.g.
    # https://github.com/ceejbot/formulaic/releases/download/v0.8.0/formulaic-aarch64-apple-darwin.tar.gz
    # GitHub percent-encodes the tag in asset URLs (a slash becomes %2F), so
    # decode it before handing it to gh, which wants the literal tag name.
    match_data = %r{^https?://github\.com/(?<owner>[^/]+)/(?<repo>[^/]+)/releases/download/(?<tag>[^/]+)/}.match(@url)
    raise ArgumentError, "Expected a GitHub release asset URL: #{@url}" unless match_data

    @owner = match_data[:owner]
    @repo = match_data[:repo]
    @tag = URI::DEFAULT_PARSER.unescape(match_data[:tag])
    @filename = URI::DEFAULT_PARSER.unescape(File.basename(@url))
  end

  def fetch(timeout: nil)
    ohai "Downloading #{url} using GitHub CLI"
    if cached_location.exist?
      puts "Already downloaded: #{cached_location}"
    else
      gh = which("gh") || "#{HOMEBREW_PREFIX}/bin/gh"
      cached_location.dirname.mkpath
      # Stage on the cache filesystem so rename is atomic. Each attempt has
      # its own output file, and a failed gh leaves no partial download.
      Dir.mktmpdir("formulaic-", cached_location.dirname.to_s) do |dir|
        output = File.join(dir, "asset")
        system_command!(gh, args: [
          "release", "download", @tag,
          "-R", "#{@owner}/#{@repo}",
          "--pattern", @filename,
          "--output", output
        ], print_stderr: true, timeout: timeout)
        File.rename(output, cached_location)
      end
    end

    symlink_location.dirname.mkpath
    FileUtils.ln_s cached_location.relative_path_from(symlink_location.dirname), symlink_location, force: true
  end
end
